"""Behaviour of scripts/update.sh and the health endpoint it relies on."""
from __future__ import annotations

import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from urllib import request as urlrequest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))
from relay_helpers import (ROOT, PYTHON, SERVER, McpClient, Relay, send_json,
                           start_http_server, stop_http_server)
import server

UPDATE = os.path.join(ROOT, "scripts", "update.sh")
INSTALL_SERVICE = os.path.join(ROOT, "scripts", "install-service.sh")
UNKNOWN_REVISION = {"commit": "unknown", "short": "unknown", "date": "unknown"}
REVISION_DATE = "2026-09-23T10:00:00+05:30"


def run_update(env_target, *args):
    env = {
        **os.environ,
        "AGENT_RELAY_DIR": env_target,
        "PATH": os.environ["PATH"],
    }
    return subprocess.run(["bash", UPDATE, *args], env=env, cwd=ROOT,
                          capture_output=True, text=True, timeout=60)


def init_repo(path, commits=2):
    """Create a tiny git repo that stands in for the installed checkout."""
    os.makedirs(path, exist_ok=True)
    env = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.com",
           "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.com"}
    def git(*args):
        subprocess.run(["git", *args], cwd=path, env=env, check=True,
                       capture_output=True, text=True)
    git("init", "-q", "-b", "main")
    for index in range(commits):
        with open(os.path.join(path, "f.txt"), "a", encoding="utf-8") as handle:
            handle.write(f"{index}\n")
        git("add", ".")
        git("commit", "-qm", f"c{index}")
    return path


def clone_repo(seed, path):
    """Clone the seed as origin/main would be, so git pull --ff-only works."""
    subprocess.run(["git", "clone", "-q", "--origin", "origin", seed, path],
                   check=True, capture_output=True, text=True)
    return path


def advance_repo(path, marker):
    """Add a commit on the checkout's main branch (as the remote would have)."""
    env = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.com",
           "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.com"}
    with open(os.path.join(path, "f.txt"), "a", encoding="utf-8") as handle:
        handle.write(f"{marker}\n")
    for arg in (("add", "."), ("commit", "-qm", marker)):
        subprocess.run(["git", *arg], cwd=path, env=env, check=True,
                       capture_output=True, text=True)


class UpdateScriptTests(unittest.TestCase):
    def test_reports_unknown_arguments(self):
        with tempfile.TemporaryDirectory() as tmp:
            result = run_update(tmp, "--bogus")
            self.assertEqual(result.returncode, 2)
            self.assertIn("usage", result.stderr)

    def test_native_service_blocks_legacy_update_before_checkout_changes(self):
        markers = (
            ".local/state/agent-relay-switch/record.json",
            ".config/systemd/user/agent-relay-native-switched.service",
            "Library/LaunchAgents/com.agent-relay.native.switched.plist",
            ".config/systemd/user/agent-relay-native.service",
            "Library/LaunchAgents/com.agent-relay.native.plist",
        )
        for marker in markers:
            with self.subTest(marker=marker), tempfile.TemporaryDirectory() as tmp:
                seed = init_repo(os.path.join(tmp, "seed"))
                checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
                advance_repo(seed, "remote")
                before = subprocess.check_output(["git", "-C", checkout, "rev-parse", "HEAD"])
                home = Path(tmp) / "home"
                path = home / marker
                path.parent.mkdir(parents=True)
                path.write_text("native", encoding="utf-8")
                env = {**os.environ, "HOME": str(home), "AGENT_RELAY_DIR": checkout}
                result = subprocess.run(["bash", UPDATE, "--force"], env=env,
                                        capture_output=True, text=True, timeout=30)
                self.assertEqual(result.returncode, 1)
                self.assertIn("native service or switch record", result.stderr)
                self.assertIn("--update-timer-only", result.stderr)
                self.assertEqual(before, subprocess.check_output(
                    ["git", "-C", checkout, "rev-parse", "HEAD"]))
                self.assertFalse((Path(checkout) / ".git/agent-relay-pending-restart").exists())
                self.assertFalse((Path(checkout) / ".git/agent-relay-update-status.json").exists())

    def test_installer_doctor_refuses_switched_service(self):
        with tempfile.TemporaryDirectory() as tmp:
            record = Path(tmp) / ".local/state/agent-relay-switch/record.json"
            record.parent.mkdir(parents=True)
            record.write_text("{}", encoding="utf-8")
            env = {**os.environ, "HOME": tmp}
            result = subprocess.run(["bash", INSTALL_SERVICE, "--doctor"], env=env,
                                    capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 1)
            self.assertIn("switched service exists", result.stderr)

    @staticmethod
    def _status(checkout):
        """The record scripts/update.sh leaves for this checkout."""
        path = os.path.join(checkout, ".git", "agent-relay-update-status.json")
        with open(path, encoding="utf-8") as handle:
            return json.load(handle)

    def test_no_change_makes_no_restart_attempt(self):
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            relay = Relay({"id": "echo", "command": PYTHON,
                           "args": ["-c", "print(1)"]})
            try:
                port = relay.base.rsplit(":", 1)[1]
                env = self._stub_env(checkout, port)
                result = self._run(env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("already up to date", result.stdout)
                with open(env["AGENT_RELAY_RESTART_LOG"], encoding="utf-8") as handle:
                    self.assertEqual(handle.read(), "", "the service was restarted")
                status = self._status(checkout)
                self.assertEqual(status["outcome"], "up_to_date")
                self.assertIs(status["pendingRestart"], False)
            finally:
                relay.close()

    def test_failed_pull_records_whether_a_restart_was_already_pending(self):
        """A refused pull records false without a marker and true after deferral,
        preserving existing marker bytes and never restarting the service."""
        for deferred in (False, True):
            with self.subTest(deferred=deferred), tempfile.TemporaryDirectory() as tmp:
                seed = init_repo(os.path.join(tmp, "seed"))
                checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
                health, port = start_http_server(
                    lambda request: send_json(request, 200, {"ok": True, "active": 0, "queued": 0}))
                self.addCleanup(stop_http_server, health)
                env = self._stub_env(checkout, str(port))
                self.addCleanup(shutil.rmtree, env["HOME"])
                self.addCleanup(shutil.rmtree, os.path.dirname(env["AGENT_RELAY_RESTART_LOG"]))
                marker = os.path.join(checkout, ".git", "agent-relay-pending-restart")
                if deferred:
                    advance_repo(seed, "deferred")
                    result = self._run(env, "--no-restart")
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIs(self._status(checkout)["pendingRestart"], True)
                    with open(marker, "rb") as handle:
                        pending_before = handle.read()

                advance_repo(checkout, "local")
                advance_repo(seed, "remote")
                result = self._run(env)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("could not fast-forward", result.stderr)
                status = self._status(checkout)
                self.assertEqual(status["outcome"], "failed")
                self.assertIs(status["pendingRestart"], deferred)
                if deferred:
                    with open(marker, "rb") as handle:
                        self.assertEqual(handle.read(), pending_before)
                else:
                    self.assertFalse(os.path.exists(marker))
                with open(env["AGENT_RELAY_RESTART_LOG"], encoding="utf-8") as handle:
                    self.assertEqual(handle.read(), "", "no service restart may run")

    def test_rewritten_history_reports_recovery_and_preserves_local_work(self):
        with tempfile.TemporaryDirectory() as tmp:
            seed = DeployedRevisionTests._checkout(tmp)
            checkout = clone_repo(seed, os.path.join(tmp, "install with spaces"))
            relay = Relay({"id": "echo", "command": PYTHON, "args": ["-c", "print(1)"]},
                          server=os.path.join(checkout, "src", "server.py"))
            self.addCleanup(relay.close)
            env = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.com",
                   "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.com"}
            def git(repo, *args):
                return subprocess.run(["git", *args], cwd=repo, env=env, check=True,
                                      capture_output=True, text=True).stdout.strip()
            Path(checkout, "local.txt").write_text("local commit\n")
            git(checkout, "add", "local.txt")
            git(checkout, "commit", "-m", "local")
            before = git(checkout, "rev-parse", "HEAD")
            Path(checkout, "uncommitted.txt").write_text("keep me\n")
            git(seed, "commit", "--amend", "-m", "rewritten")
            result = run_update(checkout)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("git reset --keep ", result.stderr)
            self.assertEqual(git(checkout, "rev-parse", "HEAD"), before)
            self.assertEqual(Path(checkout, "uncommitted.txt").read_text(), "keep me\n")
            self.assertEqual(relay.request("GET", "/healthz", token=None)[1]["update"]["reason"],
                             "diverged_history")
            git(checkout, "stash", "push", "--all")
            command = next(line.strip() for line in result.stderr.splitlines() if line.startswith("  cd "))
            subprocess.run(["bash", "-c", command], check=True, capture_output=True, text=True)
            self.assertEqual(git(checkout, "show", f"agent-relay-before-recovery-{before}:local.txt"), "local commit")
            self.assertIn("uncommitted.txt", git(checkout, "stash", "show", "--include-untracked", "--name-only"))
            advance_repo(seed, "next")
            result = run_update(checkout, "--no-restart")
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_new_commit_restarts_and_verifies_health(self):
        """A real relay runs on a helper-chosen port; uname/launchctl are stubbed
        through PATH so the restart branch runs without touching launchd."""
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            relay = Relay({"id": "echo", "command": PYTHON,
                           "args": ["-c", "print(1)"]})
            try:
                port = relay.base.rsplit(":", 1)[1]
                env = self._stub_env(checkout, port)
                # First run: up to date, no restart.
                result = self._run(env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("already up to date", result.stdout)

                # The remote gains a commit; the checkout fast-forwards to it.
                advance_repo(seed, "c-new")
                subprocess.run(["git", "fetch", "origin"], cwd=checkout, check=True,
                               capture_output=True, text=True)
                result = self._run(env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("updated:", result.stdout)
                self.assertIn("relay healthy on port", result.stdout)
                with open(env["AGENT_RELAY_RESTART_LOG"], encoding="utf-8") as handle:
                    self.assertIn("kickstart", handle.read())
                status = self._status(checkout)
                self.assertEqual(status["outcome"], "restarted")
                self.assertIs(status["pendingRestart"], False)
                self.assertEqual(status["to"],
                                 subprocess.run(["git", "rev-parse", "HEAD"], cwd=checkout,
                                                check=True, capture_output=True,
                                                text=True).stdout.strip())
                # The producer's record and the relay's reader agree, field for field.
                self.assertEqual(server.update_status(checkout), status)
            finally:
                relay.close()

    def test_a_restart_the_service_manager_refuses_is_recorded_as_failed(self):
        """Restart refusal leaves pendingRestart true for retry, as does the restart
        step's /healthz timeout. A refused pull writes a separate failed record whose
        pendingRestart mirrors any marker already on disk; that path is covered by
        test_failed_pull_records_whether_a_restart_was_already_pending."""
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            relay = Relay({"id": "echo", "command": PYTHON, "args": ["-c", "print(1)"]})
            try:
                port = relay.base.rsplit(":", 1)[1]
                env = self._stub_env(checkout, port, restart_fails=True)
                advance_repo(seed, "c-new")
                subprocess.run(["git", "fetch", "origin"], cwd=checkout, check=True,
                               capture_output=True, text=True)

                result = self._run(env)
                self.assertEqual(result.returncode, 1, result.stdout)
                status = self._status(checkout)
                self.assertEqual(status["outcome"], "failed")
                self.assertIs(status["pendingRestart"], True)
                self.assertTrue(os.path.exists(
                    os.path.join(checkout, ".git", "agent-relay-pending-restart")))
            finally:
                relay.close()

    def test_new_commit_with_busy_relay_skips_restart_unless_forced(self):
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            relay = Relay({"id": "slow", "command": PYTHON,
                           "args": ["-c", "import time; time.sleep(30)"]})
            try:
                port = relay.base.rsplit(":", 1)[1]
                env = self._stub_env(checkout, port)
                advance_repo(seed, "c-new")
                subprocess.run(["git", "fetch", "origin"], cwd=checkout, check=True,
                               capture_output=True, text=True)

                _, submitted = relay.submit(agentId="slow", input="long work")
                self.assertTrue(submitted["id"])

                result = self._run(env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("skipping restart", result.stdout)
                status = self._status(checkout)
                self.assertEqual(status["outcome"], "updated")
                self.assertIs(status["pendingRestart"], True)

                # Another commit arrives while the task is still running.
                advance_repo(seed, "c-newer")
                subprocess.run(["git", "fetch", "origin"], cwd=checkout, check=True,
                               capture_output=True, text=True)
                result = self._run(env, "--force")
                with open(env["AGENT_RELAY_RESTART_LOG"], encoding="utf-8") as handle:
                    self.assertIn("kickstart", handle.read())
            finally:
                relay.close()

    def test_no_restart_defers_without_waiting_for_idle(self):
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            relay = Relay({"id": "slow", "command": PYTHON,
                           "args": ["-c", "import time; time.sleep(30)"]})
            try:
                port = relay.base.rsplit(":", 1)[1]
                env = self._stub_env(checkout, port)
                advance_repo(seed, "c-new")
                subprocess.run(["git", "fetch", "origin"], cwd=checkout, check=True,
                               capture_output=True, text=True)
                relay.submit(agentId="slow", input="long work")

                result = self._run(env, "--no-restart")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("--no-restart: restart deferred", result.stdout)
                pending = os.path.join(checkout, ".git", "agent-relay-pending-restart")
                self.assertTrue(os.path.exists(pending))
                status = self._status(checkout)
                self.assertEqual(status["outcome"], "updated")
                self.assertIs(status["pendingRestart"], True)
                with open(env["AGENT_RELAY_RESTART_LOG"], encoding="utf-8") as handle:
                    self.assertEqual(handle.read(), "")
            finally:
                relay.close()

    def test_unknown_health_escalates_after_one_deferral(self):
        """A pre-feature relay that cannot report counts must not defer forever:
        the first run records the deferral, the second run restarts it."""
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            # A 'relay' whose /healthz answers ok but without the new counts.
            server, port = start_http_server(lambda request: send_json(
                request, 200, {"ok": True, "agents": 1, "tasks": 0}))
            try:
                env = self._stub_env(checkout, str(port))
                advance_repo(seed, "c-new")
                subprocess.run(["git", "fetch", "origin"], cwd=checkout, check=True,
                               capture_output=True, text=True)

                result = self._run(env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("skipping restart", result.stdout)
                with open(env["AGENT_RELAY_RESTART_LOG"], encoding="utf-8") as handle:
                    self.assertEqual(handle.read(), "")

                result = self._run(env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("completing a restart deferred earlier", result.stdout)
                self.assertIn("relay healthy on port", result.stdout)
                with open(env["AGENT_RELAY_RESTART_LOG"], encoding="utf-8") as handle:
                    self.assertIn("kickstart", handle.read())
            finally:
                stop_http_server(server)

    def test_busy_relay_with_a_pending_restart_is_deferred_again(self):
        """Escalation only overrides an unreadable verdict: a relay that visibly
        reports busy tasks keeps being deferred."""
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            relay = Relay({"id": "slow", "command": PYTHON,
                           "args": ["-c", "import time; time.sleep(30)"]})
            try:
                port = relay.base.rsplit(":", 1)[1]
                env = self._stub_env(checkout, port)
                advance_repo(seed, "c-new")
                subprocess.run(["git", "fetch", "origin"], cwd=checkout, check=True,
                               capture_output=True, text=True)

                relay.submit(agentId="slow", input="long work")
                result = self._run(env)
                self.assertIn("skipping restart", result.stdout)
                result = self._run(env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("skipping restart", result.stdout)
                with open(env["AGENT_RELAY_RESTART_LOG"], encoding="utf-8") as handle:
                    self.assertEqual(handle.read(), "")
                status = self._status(checkout)
                self.assertEqual(status["outcome"], "updated")
                self.assertIs(status["pendingRestart"], True)
            finally:
                relay.close()

    def test_no_restart_never_restarts_even_when_idle(self):
        """--no-restart must defer even on a fresh update with an idle relay."""
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            relay = Relay({"id": "echo", "command": PYTHON,
                           "args": ["-c", "print(1)"]})
            try:
                port = relay.base.rsplit(":", 1)[1]
                env = self._stub_env(checkout, port)
                advance_repo(seed, "c-new")
                subprocess.run(["git", "fetch", "origin"], cwd=checkout, check=True,
                               capture_output=True, text=True)

                result = self._run(env, "--no-restart")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("--no-restart: restart deferred", result.stdout)
                with open(env["AGENT_RELAY_RESTART_LOG"], encoding="utf-8") as handle:
                    self.assertEqual(handle.read(), "")

                # A later plain run completes it.
                result = self._run(env)
                self.assertIn("completing a restart deferred earlier", result.stdout)
                with open(env["AGENT_RELAY_RESTART_LOG"], encoding="utf-8") as handle:
                    self.assertIn("kickstart", handle.read())
            finally:
                relay.close()

    def test_deferred_restart_completes_on_a_later_idle_run(self):
        """A restart skipped while busy must not be lost: the next run, still
        up to date, completes it once the relay is idle again."""
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            relay = Relay({"id": "slow", "command": PYTHON,
                           "args": ["-c", "import time; time.sleep(2)"]})
            try:
                port = relay.base.rsplit(":", 1)[1]
                env = self._stub_env(checkout, port)
                advance_repo(seed, "c-new")
                subprocess.run(["git", "fetch", "origin"], cwd=checkout, check=True,
                               capture_output=True, text=True)

                _, submitted = relay.submit(agentId="slow", input="work in flight")
                result = self._run(env)
                self.assertIn("skipping restart", result.stdout)
                pending = os.path.join(checkout, ".git", "agent-relay-pending-restart")
                self.assertTrue(os.path.exists(pending))

                relay.wait_task(submitted["id"])
                result = self._run(env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("completing a restart deferred earlier", result.stdout)
                with open(env["AGENT_RELAY_RESTART_LOG"], encoding="utf-8") as handle:
                    self.assertIn("kickstart", handle.read())
                self.assertFalse(os.path.exists(pending))
            finally:
                relay.close()

    def test_bootstrapping_without_the_setup_script_fails_with_a_clear_error(self):
        """update.sh resolves the bundled setup script relative to itself; run it
        from a bare scripts/ dir so the guard (not a network clone) is tested."""
        with tempfile.TemporaryDirectory() as tmp:
            scripts = os.path.join(tmp, "scripts")
            os.makedirs(scripts)
            shutil.copy(UPDATE, os.path.join(scripts, "update.sh"))
            target = os.path.join(tmp, "install")
            os.makedirs(target)
            env = {**os.environ, "AGENT_RELAY_DIR": target}
            result = subprocess.run(["bash", os.path.join(scripts, "update.sh")],
                                    env=env, cwd=ROOT, capture_output=True, text=True,
                                    timeout=30)
            self.assertEqual(result.returncode, 1)
            self.assertIn("setup script not found", result.stderr)

    @staticmethod
    def _stub_env(checkout, port, service_restart_log=None, restart_fails=False):
        stubs = tempfile.mkdtemp(prefix="a2a-stubs-")
        if service_restart_log is None:
            service_restart_log = os.path.join(stubs, "restarts.log")
        open(service_restart_log, "w").close()
        # restart_fails stands in for a launchctl that refuses the kickstart: one of the two
        # record_status call sites no test reaches when every stub succeeds. The other is the
        # `failed true` scripts/update.sh:186 writes when /healthz never answers after a
        # restart, which no test drives either.
        launchctl = (f"echo \"stubbed restart: $*\" >> {service_restart_log}\n"
                     + ("exit 1\n" if restart_fails else ""))
        for name, body in (
                ("uname", "echo Darwin\n"),
                ("launchctl", launchctl),
        ):
            stub = os.path.join(stubs, name)
            with open(stub, "w", encoding="utf-8") as handle:
                handle.write(f"#!/bin/sh\n{body}")
            os.chmod(stub, 0o755)
        # A fake HOME with a service plist so the Darwin restart branch runs.
        home = tempfile.mkdtemp(prefix="a2a-home-")
        plist_dir = os.path.join(home, "Library", "LaunchAgents")
        os.makedirs(plist_dir)
        open(os.path.join(plist_dir, "com.agent-relay.plist"), "w").close()
        return {**os.environ, "AGENT_RELAY_DIR": checkout, "HOME": home,
                "PATH": f"{stubs}:{os.environ['PATH']}", "A2A_RELAY_PORT": port,
                "AGENT_RELAY_RESTART_LOG": service_restart_log}

    @staticmethod
    def _run(env, *args):
        return subprocess.run(["bash", UPDATE, *args], env=env, cwd=ROOT,
                              capture_output=True, text=True, timeout=60)


class UpdateTimerTests(unittest.TestCase):
    """install-service.sh generates the update timer's launchd plist on Darwin
    (stubbed uname) unless --no-update-timer is given, and --uninstall removes
    both files."""

    @staticmethod
    def _fake_checkout(checkout, release_check=True):
        """install-service.sh only checks the layout, not a real checkout."""
        os.makedirs(os.path.join(checkout, "src"), exist_ok=True)
        open(os.path.join(checkout, "src", "server.py"), "w").close()
        if release_check:
            open(os.path.join(checkout, "src", "release_discovery.py"), "w").close()

    def _env(self, tmp, checkout, system="Darwin"):
        """Stub uname, launchctl and systemctl; each service-manager call is
        appended to <tmp>/service-manager.log as '<tool> <arguments>'."""
        stubs = os.path.join(tmp, "stubs")
        os.makedirs(stubs)
        log = os.path.join(tmp, "service-manager.log")
        launchctl = f'''echo "launchctl $*" >> "{log}"
case "$1" in
  bootout)
    [ "${{AGENT_RELAY_LAUNCHCTL_UPDATE_LOADED:-0}}" = 1 ] && exit 0
    exit 1 ;;
  unload)
    [ -f "$2" ] && exit 0
    exit 1 ;;
esac
exit 0
'''
        for name, body in (("uname", f"echo {system}\n"),
                           ("launchctl", launchctl),
                           ("systemctl", f'echo "systemctl $*" >> "{log}"\n')):
            stub = os.path.join(stubs, name)
            with open(stub, "w", encoding="utf-8") as handle:
                handle.write(f"#!/bin/sh\n{body}")
            os.chmod(stub, 0o755)
        return {**os.environ, "HOME": tmp, "AGENT_RELAY_DIR": checkout,
                "PATH": f"{stubs}:{os.environ['PATH']}",
                "AGENT_RELAY_RUNTIME": "python",
                "AGENT_RELAY_PYTHON": PYTHON}

    @staticmethod
    def _read_update_plist(tmp):
        """Parse the generated checker plist with plistlib (syntax-level only;
        this does not verify that launchd accepts the plist's semantics)."""
        with open(os.path.join(tmp, "Library", "LaunchAgents",
                               "com.agent-relay.update.plist"), "rb") as handle:
            return plistlib.load(handle)

    @staticmethod
    def _systemd_section(body, section):
        """Return a mapping of section name to its (directive, value) pairs for
        the requested section of a generated systemd unit body."""
        directives = {}
        current = None
        for line in body.splitlines():
            if line.startswith("[") and line.endswith("]"):
                current = line[1:-1]
                directives.setdefault(current, [])
            elif current and "=" in line:
                name, _, value = line.partition("=")
                directives[current].append((name, value))
        return {name: values for name, values in directives.items()
                if name == section}

    def _systemd_section_for(self, body, section, unit):
        sections = self._systemd_section(body, section)
        self.assertIn(section, sections, f"{unit} is missing its [{section}] section")
        return sections[section]

    @staticmethod
    def _take_log(tmp):
        """Return the service-manager calls since the last call, then clear the log."""
        log = os.path.join(tmp, "service-manager.log")
        if not os.path.exists(log):
            return []
        with open(log, encoding="utf-8") as handle:
            lines = handle.read().splitlines()
        os.remove(log)
        return lines

    def test_with_update_timer_installs_and_uninstall_removes_both(self):
        install_service = os.path.join(ROOT, "scripts", "install-service.sh")
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            env = self._env(tmp, checkout)
            self._fake_checkout(checkout)

            result = subprocess.run(
                ["bash", install_service, "--with-update-timer"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertNotIn("unknown argument", result.stderr)
            service_plist = os.path.join(
                tmp, "Library", "LaunchAgents", "com.agent-relay.plist")
            update_plist = os.path.join(
                tmp, "Library", "LaunchAgents", "com.agent-relay.update.plist")
            self.assertTrue(os.path.exists(service_plist))
            self.assertTrue(os.path.exists(update_plist))
            timer = self._read_update_plist(tmp)
            self.assertEqual(timer["StartInterval"], 21600)
            self.assertEqual(timer["ProgramArguments"],
                             [PYTHON, f"{checkout}/src/release_discovery.py",
                              "--cache-offer"])
            self.assertNotIn("scripts/update.sh", " ".join(timer["ProgramArguments"]))
            self.assertEqual(timer["Label"], "com.agent-relay.update")
            self.assertEqual(timer["EnvironmentVariables"],
                             {"PATH": mock.ANY})
            self.assertNotIn("A2A_RELAY_PORT", timer["EnvironmentVariables"])
            self.assertNotIn("AGENT_RELAY_DIR", timer["EnvironmentVariables"])
            with open(service_plist, "rb") as handle:
                relay = plistlib.load(handle)
            self.assertEqual(relay["EnvironmentVariables"]["A2A_RELAY_PORT"], "43124")
            self.assertEqual(relay["WorkingDirectory"], checkout)

            result = subprocess.run(
                ["bash", install_service, "--uninstall"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(os.path.exists(service_plist))
            self.assertFalse(os.path.exists(update_plist))

    def test_interval_env_override_lands_in_the_plist(self):
        install_service = os.path.join(ROOT, "scripts", "install-service.sh")
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            env = {**self._env(tmp, checkout), "AGENT_RELAY_UPDATE_INTERVAL_SECS": "60"}
            self._fake_checkout(checkout)
            result = subprocess.run(
                ["bash", install_service, "--with-update-timer"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(self._read_update_plist(tmp)["StartInterval"], 60)

    def test_update_timer_checks_at_load_as_well_as_on_its_interval(self):
        """A device that stays up between firings still checks when the session loads."""
        install_service = os.path.join(ROOT, "scripts", "install-service.sh")
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            env = self._env(tmp, checkout)
            self._fake_checkout(checkout)
            result = subprocess.run(
                ["bash", install_service, "--with-update-timer"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            timer = self._read_update_plist(tmp)
            self.assertIs(timer["RunAtLoad"], True)
            self.assertEqual(timer["StartInterval"], 21600)

    def _install(self, env, *args):
        return subprocess.run(["bash", INSTALL_SERVICE, *args], env=env, cwd=ROOT,
                              capture_output=True, text=True, timeout=30)

    def _migration_fixture(self, tmp, system):
        checkout = os.path.join(tmp, "checkout with & spaces")
        env = self._env(tmp, checkout, system=system)
        self._fake_checkout(checkout)
        # If any command actually executed the checker, the fixture would fail.
        Path(checkout, "src", "release_discovery.py").write_text(
            "raise AssertionError('installer ran the checker')\n", encoding="utf-8")
        log = os.path.join(tmp, "service-manager.log")
        systemctl = f'''echo "systemctl $*" >> "{log}"
case "$2:$4" in
  show:LoadState)
    if [ -f "$HOME/systemd-reloaded" ]; then state=loaded
    else
      case "$6" in
        agent-relay-update.service) state="${{UPDATE_SERVICE_LOAD_STATE:-loaded}}" ;;
        *) state="${{TIMER_LOAD_STATE:-loaded}}" ;;
      esac
    fi
    printf '%s\\n' "$state"
    [ "$state" != not-found ]
    exit $? ;;
  show:FragmentPath)
    if [ "$6" = "${{NONCANONICAL_UNIT:-none}}" ]; then
      printf '%s\\n' "/usr/lib/systemd/user/$6"
    else
      printf '%s\\n' "$HOME/.config/systemd/user/$6"
    fi ;;
  show:DropInPaths)
    if [ "$6" = "${{DROP_IN_UNIT:-none}}" ] ||
       {{ [ -f "$HOME/systemd-reloaded" ] && [ "$6" = "${{POST_RELOAD_DROP_IN_UNIT:-none}}" ]; }}; then
      printf '%s\\n' "/etc/systemd/user/$6.d/override.conf"
    fi ;;
  show:ActiveState)
    [ "${{UPDATE_SERVICE_LOAD_STATE:-loaded}}" != not-found ] || exit 1
    printf '%s\\n' "${{UPDATE_JOB_STATE:-inactive}}" ;;
  daemon-reload:*) touch "$HOME/systemd-reloaded" ;;
esac
[ "$2" != "${{FAIL_MANAGER_OPERATION:-none}}" ]
'''
        launchctl = f'''echo "launchctl $*" >> "{log}"
case "$1:$2" in
  print:*/com.agent-relay.update)
    if [ "${{UPDATE_JOB_STATE:-inactive}}" = absent ]; then exit 1; fi
    printf 'path = %s/Library/LaunchAgents/com.agent-relay.update.plist\\n' "$HOME"
    if [ "${{UPDATE_JOB_STATE:-inactive}}" = active ]; then
      printf 'active count = 1\\nstate = running\\npid = 77\\n'
    else
      printf 'active count = 0\\nstate = not running\\n'
    fi
    ;;
esac
[ "$1" != "${{FAIL_MANAGER_OPERATION:-none}}" ]
'''
        for name, body in (("systemctl", systemctl), ("launchctl", launchctl),
                           ("git", f'echo "unexpected git $*" >> "{log}"; exit 99\n'),
                           ("curl", f'echo "unexpected curl $*" >> "{log}"; exit 99\n')):
            stub = Path(tmp, "stubs", name)
            stub.write_text("#!/bin/sh\n" + body, encoding="utf-8")
            stub.chmod(0o755)
        wrapper = Path(tmp, ".local", "bin", "agent-relay")
        wrapper.parent.mkdir(parents=True)
        wrapper.write_text("someone else's wrapper\n", encoding="utf-8")
        if system == "Darwin":
            directory = Path(tmp, "Library", "LaunchAgents")
            siblings = [directory / "com.agent-relay.plist",
                        directory / "com.agent-relay.artifacts.plist"]
            updates = [directory / "com.agent-relay.update.plist"]
        else:
            directory = Path(tmp, ".config", "systemd", "user")
            siblings = [directory / "agent-relay.service", directory / "agent-relay-artifacts.service"]
            updates = [directory / "agent-relay-update.service", directory / "agent-relay-update.timer"]
        directory.mkdir(parents=True)
        for sibling in siblings:
            sibling.write_text("untouched service\n", encoding="utf-8")
        for update in updates:
            update.write_text(f"legacy {checkout}/scripts/update.sh\n", encoding="utf-8")
        preserved = {path: (path.read_bytes(), path.stat().st_mtime_ns)
                     for path in [wrapper, *siblings]}
        return checkout, env, updates, preserved

    def assert_migration_preserved(self, files):
        for file, snapshot in files.items():
            self.assertEqual((file.read_bytes(), file.stat().st_mtime_ns), snapshot, file)

    def test_update_timer_only_migrates_both_platforms_without_touching_services(self):
        for system in ("Darwin", "Linux"):
            with self.subTest(system=system), tempfile.TemporaryDirectory() as tmp:
                checkout, env, updates, preserved = self._migration_fixture(tmp, system)
                env["AGENT_RELAY_UPDATE_INTERVAL_SECS"] = "3600"
                for _ in range(2):
                    result = self._install(env, "--update-timer-only")
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn("notification-only release check installed", result.stdout)
                    self.assert_migration_preserved(preserved)
                    calls = self._take_log(tmp)
                    if system == "Darwin":
                        domain = f"gui/{os.getuid()}"
                        job = f"{domain}/com.agent-relay.update"
                        self.assertEqual(calls, [f"launchctl print {job}",
                                                 f"launchctl bootout {job}",
                                                 f"launchctl bootstrap {domain} {updates[0]}"])
                        timer = self._read_update_plist(tmp)
                        self.assertEqual(timer["ProgramArguments"], [
                            PYTHON, f"{checkout}/src/release_discovery.py", "--cache-offer"])
                        self.assertEqual(timer["StartInterval"], 3600)
                    else:
                        mutations = [call for call in calls if " show " not in call]
                        self.assertEqual(mutations, [
                            "systemctl --user stop agent-relay-update.timer",
                            "systemctl --user daemon-reload",
                            "systemctl --user enable --now agent-relay-update.timer",
                        ])
                        self.assertIn("systemctl --user show -p ActiveState --value agent-relay-update.service",
                                      calls)
                        after_reload = calls[calls.index("systemctl --user daemon-reload") + 1:-1]
                        self.assertEqual(after_reload, [
                            f"systemctl --user show -p {prop} --value agent-relay-update.{unit}"
                            for unit in ("service", "timer")
                            for prop in ("LoadState", "FragmentPath", "DropInPaths")
                        ])
                        body = updates[0].read_text(encoding="utf-8")
                        self.assertIn(f'ExecStart="{PYTHON}" "{checkout}/src/release_discovery.py" --cache-offer', body)
                        self.assertIn("OnUnitActiveSec=3600", updates[1].read_text(encoding="utf-8"))
                    self.assertTrue(all("scripts/update.sh" not in p.read_text() for p in updates))

    def test_switched_timer_only_pauses_and_preserves_rollback_definitions(self):
        for system in ("Darwin", "Linux"):
            with self.subTest(system=system), tempfile.TemporaryDirectory() as tmp:
                checkout, env, updates, preserved = self._migration_fixture(tmp, system)
                record = Path(tmp, ".local/state/agent-relay-switch/record.json")
                record.parent.mkdir(parents=True)
                record.write_text('{"timer_was_on": true}', encoding="utf-8")
                before = [path.read_bytes() for path in updates]
                result = self._install(env, "--update-timer-only")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("retained for switch-back", result.stdout)
                self.assertEqual(before, [path.read_bytes() for path in updates])
                self.assert_migration_preserved(preserved)
                calls = Path(tmp, "service-manager.log").read_text()
                self.assertNotIn("disable", calls)
                self.assertNotIn("enable", calls)

    def test_update_timer_only_refuses_running_legacy_job_without_rewriting(self):
        for system in ("Darwin", "Linux"):
            with self.subTest(system=system), tempfile.TemporaryDirectory() as tmp:
                _, env, updates, preserved = self._migration_fixture(tmp, system)
                old = {path: path.read_bytes() for path in updates}
                env["UPDATE_JOB_STATE"] = "active"
                result = self._install(env, "--update-timer-only")
                self.assertEqual(result.returncode, 1)
                self.assertNotIn("notification-only release check installed", result.stdout)
                self.assert_migration_preserved(preserved)
                self.assertEqual({path: path.read_bytes() for path in updates}, old)
                calls = self._take_log(tmp)
                if system == "Darwin":
                    self.assertEqual(calls, [f"launchctl print gui/{os.getuid()}/com.agent-relay.update"])
                else:
                    self.assertEqual([call for call in calls if " show " not in call],
                                     ["systemctl --user stop agent-relay-update.timer"])
                    self.assertIn("systemctl --user show -p ActiveState --value agent-relay-update.service",
                                  calls)
                    self.assertIn("timer remains paused", result.stderr)

    def test_update_timer_only_validates_before_any_manager_changes(self):
        for bad_input in ("missing", "syntax", "interval", "symlink", "conflict"):
            with self.subTest(bad_input=bad_input), tempfile.TemporaryDirectory() as tmp:
                checkout, env, updates, preserved = self._migration_fixture(tmp, "Linux")
                args = ["--update-timer-only"]
                checker = Path(checkout, "src", "release_discovery.py")
                if bad_input == "missing":
                    checker.unlink()
                elif bad_input == "syntax":
                    checker.write_text("def (\n", encoding="utf-8")
                elif bad_input == "interval":
                    env["AGENT_RELAY_UPDATE_INTERVAL_SECS"] = "0"
                elif bad_input == "symlink":
                    updates[0].unlink()
                    updates[0].symlink_to(next(iter(preserved)))
                else:
                    args.append("--uninstall")
                result = self._install(env, *args)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("notification-only release check installed", result.stdout)
                self.assertEqual(self._take_log(tmp), [])
                self.assert_migration_preserved(preserved)

    def test_update_timer_only_handles_absent_legacy_job(self):
        for system in ("Darwin", "Linux"):
            with self.subTest(system=system), tempfile.TemporaryDirectory() as tmp:
                _, env, updates, preserved = self._migration_fixture(tmp, system)
                for path in updates:
                    path.unlink()
                env.update(UPDATE_JOB_STATE="absent" if system == "Darwin" else "inactive",
                           TIMER_LOAD_STATE="not-found", UPDATE_SERVICE_LOAD_STATE="not-found")
                result = self._install(env, "--update-timer-only")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assert_migration_preserved(preserved)
                self.assertTrue(all(path.is_file() for path in updates))
                calls = self._take_log(tmp)
                self.assertFalse(any(" stop " in call or " bootout " in call for call in calls))
                if system == "Linux":
                    self.assertIn("systemctl --user show -p LoadState --value agent-relay-update.service",
                                  calls)
                    self.assertNotIn("systemctl --user show -p ActiveState --value agent-relay-update.service",
                                     calls)

    def test_update_timer_only_refuses_systemd_overrides_before_pausing(self):
        for setting in ("DROP_IN_UNIT", "NONCANONICAL_UNIT"):
            for unit in ("agent-relay-update.service", "agent-relay-update.timer"):
                with self.subTest(setting=setting, unit=unit), tempfile.TemporaryDirectory() as tmp:
                    _, env, updates, preserved = self._migration_fixture(tmp, "Linux")
                    old = {path: path.read_bytes() for path in updates}
                    env[setting] = unit
                    result = self._install(env, "--update-timer-only")
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("noncanonical fragment or drop-ins", result.stderr)
                    self.assertNotIn("notification-only release check installed", result.stdout)
                    self.assertEqual({path: path.read_bytes() for path in updates}, old)
                    self.assertTrue(all(" show " in call for call in self._take_log(tmp)))
                    self.assert_migration_preserved(preserved)

    def test_update_timer_only_checks_effective_systemd_units_before_arming(self):
        with tempfile.TemporaryDirectory() as tmp:
            _, env, _, preserved = self._migration_fixture(tmp, "Linux")
            env["POST_RELOAD_DROP_IN_UNIT"] = "agent-relay-update.service"
            result = self._install(env, "--update-timer-only")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("noncanonical fragment or drop-ins", result.stderr)
            self.assertNotIn("notification-only release check installed", result.stdout)
            self.assertEqual([call for call in self._take_log(tmp) if " show " not in call], [
                "systemctl --user stop agent-relay-update.timer", "systemctl --user daemon-reload",
            ])
            self.assert_migration_preserved(preserved)

    def test_update_timer_only_replaces_one_inode_without_mutating_hardlinked_unit(self):
        with tempfile.TemporaryDirectory() as tmp:
            _, env, updates, preserved = self._migration_fixture(tmp, "Linux")
            updates[0].unlink()
            sibling = next(iter(preserved))
            os.link(sibling, updates[0])
            result = self._install(env, "--update-timer-only")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assert_migration_preserved(preserved)
            self.assertNotEqual(sibling.stat().st_ino, updates[0].stat().st_ino)
            self.assertIn("release_discovery.py", updates[0].read_text())

    def test_update_timer_only_manager_error_does_not_report_success(self):
        for system, fail in (("Darwin", "bootstrap"), ("Linux", "enable")):
            with self.subTest(system=system), tempfile.TemporaryDirectory() as tmp:
                _, env, _, preserved = self._migration_fixture(tmp, system)
                env["FAIL_MANAGER_OPERATION"] = fail
                result = self._install(env, "--update-timer-only")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("may leave its timer inactive", result.stdout)
                self.assertNotIn("release-check timer installed:", result.stdout)
                self.assertNotIn("notification-only release check installed", result.stdout)
                self.assert_migration_preserved(preserved)

    def test_plain_install_also_installs_the_update_timer(self):
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            env = self._env(tmp, checkout)
            self._fake_checkout(checkout)
            agents = os.path.join(tmp, "Library", "LaunchAgents")

            result = self._install(env)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue(os.path.exists(os.path.join(agents, "com.agent-relay.plist")))
            self.assertTrue(os.path.exists(os.path.join(agents, "com.agent-relay.update.plist")))
            self.assertIn("release-check timer installed", result.stdout)

            result = self._install(env, "--uninstall")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(os.listdir(agents), [])

    def test_no_update_timer_installs_only_the_service(self):
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            env = self._env(tmp, checkout)
            self._fake_checkout(checkout)
            agents = os.path.join(tmp, "Library", "LaunchAgents")

            result = self._install(env, "--no-update-timer")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertNotIn("unknown argument", result.stderr)
            self.assertEqual(os.listdir(agents), ["com.agent-relay.plist"])
            self.assertIn("no release-check timer installed", result.stdout)
            self.assertNotIn("removed", result.stdout)
            # Both label-based and plist-based unload attempts fail when neither exists.
            calls = self._take_log(tmp)
            self.assertIn("launchctl bootout gui/", "\n".join(calls))
            self.assertIn("com.agent-relay.update.plist", "\n".join(calls))

    def test_no_update_timer_removes_an_update_timer_from_an_earlier_install(self):
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            env = self._env(tmp, checkout)
            self._fake_checkout(checkout)
            agents = os.path.join(tmp, "Library", "LaunchAgents")
            service_plist = os.path.join(agents, "com.agent-relay.plist")
            update_plist = os.path.join(agents, "com.agent-relay.update.plist")

            self.assertEqual(self._install(env).returncode, 0)
            self.assertTrue(os.path.exists(update_plist))
            self._take_log(tmp)

            result = self._install(env, "--no-update-timer")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(os.path.exists(update_plist))
            self.assertTrue(os.path.exists(service_plist))
            self.assertEqual(os.listdir(agents), ["com.agent-relay.plist"])
            self.assertIn(f"launchctl unload {update_plist}", self._take_log(tmp))
            self.assertIn("removed the existing release-check timer", result.stdout)
            self.assertNotIn("no release-check timer installed", result.stdout)

    def test_no_update_timer_unloads_a_loaded_job_when_its_plist_is_missing(self):
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            env = {**self._env(tmp, checkout),
                   "AGENT_RELAY_LAUNCHCTL_UPDATE_LOADED": "1"}
            self._fake_checkout(checkout)
            agents = os.path.join(tmp, "Library", "LaunchAgents")

            result = self._install(env, "--no-update-timer")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue(os.path.exists(os.path.join(agents, "com.agent-relay.plist")))
            self.assertFalse(os.path.exists(os.path.join(agents, "com.agent-relay.update.plist")))
            self.assertIn(f"launchctl bootout gui/{os.getuid()}/com.agent-relay.update",
                          self._take_log(tmp))
            self.assertIn("removed the existing release-check timer", result.stdout)
            self.assertNotIn("no release-check timer installed", result.stdout)

    def test_uninstall_unloads_a_loaded_job_when_its_plist_is_missing(self):
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            env = {**self._env(tmp, checkout),
                   "AGENT_RELAY_LAUNCHCTL_UPDATE_LOADED": "1"}
            self._fake_checkout(checkout)
            result = self._install(env, "--uninstall")
            self.assertEqual(result.returncode, 0, result.stderr)
            calls = self._take_log(tmp)
            self.assertIn(f"launchctl bootout gui/{os.getuid()}/com.agent-relay.update",
                          calls)
            self.assertIn("removed the release-check timer (com.agent-relay.update)",
                          result.stdout)

    def test_no_update_timer_removes_the_systemd_update_units_but_keeps_the_service(self):
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            env = self._env(tmp, checkout, system="Linux")
            self._fake_checkout(checkout)
            units = os.path.join(tmp, ".config", "systemd", "user")

            self.assertEqual(self._install(env).returncode, 0)
            self.assertEqual(sorted(os.listdir(units)),
                             ["agent-relay-update.service", "agent-relay-update.timer",
                              "agent-relay.service"])
            self._take_log(tmp)

            result = self._install(env, "--no-update-timer")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(os.listdir(units), ["agent-relay.service"])
            self.assertIn("systemctl --user disable --now agent-relay-update.timer",
                          self._take_log(tmp))
            self.assertIn("removed the existing release-check timer", result.stdout)
            self.assertNotIn("no release-check timer installed", result.stdout)

    def test_no_update_timer_on_linux_without_an_earlier_timer_says_so(self):
        with tempfile.TemporaryDirectory() as tmp:
            seed = init_repo(os.path.join(tmp, "seed"))
            checkout = clone_repo(seed, os.path.join(tmp, "checkout"))
            env = self._env(tmp, checkout, system="Linux")
            self._fake_checkout(checkout)
            units = os.path.join(tmp, ".config", "systemd", "user")

            result = self._install(env, "--no-update-timer")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(os.listdir(units), ["agent-relay.service"])
            self.assertIn("no release-check timer installed", result.stdout)
            self.assertNotIn("removed", result.stdout)
            self.assertFalse([line for line in self._take_log(tmp)
                              if "update.timer" in line])

    def test_missing_checkout_refuses_without_effects_then_accepts_an_existing_target(self):
        for system in ("Darwin", "Linux"):
            with self.subTest(system=system), tempfile.TemporaryDirectory() as tmp:
                checkout = os.path.join(tmp, "checkout")
                os.makedirs(checkout)
                env = self._env(tmp, checkout, system=system)

                result = self._install(env)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("does not look like an agent-relay checkout", result.stderr)
                self.assertIn("set AGENT_RELAY_DIR to an existing checkout containing src/server.py",
                              result.stderr)
                self.assertIn("then rerun this installer", result.stderr)
                self.assertEqual(os.listdir(checkout), [])
                for path in ("Library/LaunchAgents", ".config/systemd/user",
                             ".local/state/agent-relay"):
                    self.assertFalse(os.path.exists(os.path.join(tmp, path)), path)
                self.assertEqual(self._take_log(tmp), [])

                existing = os.path.join(tmp, "existing-checkout")
                self._fake_checkout(existing)
                retried = self._install({**env, "AGENT_RELAY_DIR": existing})
                self.assertEqual(retried.returncode, 0, retried.stderr)
                self.assertEqual(os.listdir(checkout), [])
                self.assertTrue(self._take_log(tmp), "the selected checkout was not installed")

    def test_missing_checker_fails_before_scheduling_on_darwin(self):
        """A checkout without the release checker is rejected before any timer
        file is created or any service-manager scheduling call is made."""
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(tmp, "checkout")
            env = self._env(tmp, checkout)
            self._fake_checkout(checkout, release_check=False)
            os.makedirs(os.path.join(checkout, ".git"))
            agents = os.path.join(tmp, "Library", "LaunchAgents")

            result = self._install(env)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("release_discovery.py not found", result.stderr)
            self.assertIn(f"{checkout}/scripts/update.sh not found", result.stderr)
            self.assertNotIn(f"{checkout}/.git directory not found", result.stderr)
            self.assertIn(f"restore a complete Git checkout at {checkout}", result.stderr)
            self.assertNotIn("AGENT_RELAY_DIR=", result.stderr)
            self.assertIn("--no-update-timer", result.stderr)
            self.assertFalse(os.path.exists(
                os.path.join(agents, "com.agent-relay.update.plist")))
            self.assertFalse(os.path.exists(
                os.path.join(tmp, ".local", "state", "agent-relay")))
            calls = "".join(self._take_log(tmp))
            self.assertNotIn("load", calls)
            self.assertNotIn("enable", calls)

    def test_missing_checker_fails_before_scheduling_on_linux(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(tmp, "checkout")
            env = self._env(tmp, checkout, system="Linux")
            self._fake_checkout(checkout, release_check=False)
            os.makedirs(os.path.join(checkout, ".git"))
            units = os.path.join(tmp, ".config", "systemd", "user")

            result = self._install(env)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("release_discovery.py not found", result.stderr)
            self.assertIn(f"{checkout}/scripts/update.sh not found", result.stderr)
            self.assertNotIn(f"{checkout}/.git directory not found", result.stderr)
            self.assertIn(f"restore a complete Git checkout at {checkout}", result.stderr)
            self.assertNotIn("AGENT_RELAY_DIR=", result.stderr)
            self.assertIn("--no-update-timer", result.stderr)
            self.assertFalse(os.path.exists(
                os.path.join(units, "agent-relay-update.timer")))
            self.assertFalse(os.path.exists(
                os.path.join(units, "agent-relay-update.service")))
            self.assertFalse(os.path.exists(
                os.path.join(tmp, ".local", "state", "agent-relay")))
            calls = "".join(self._take_log(tmp))
            self.assertNotIn("enable", calls)
            self.assertNotIn("daemon-reload", calls)

    def test_missing_git_metadata_omits_the_refresh_command_even_when_an_updater_exists(self):
        for system in ("Darwin", "Linux"):
            with self.subTest(system=system), tempfile.TemporaryDirectory() as tmp:
                checkout = os.path.join(tmp, "partial checkout")
                self._fake_checkout(checkout, release_check=False)
                os.makedirs(os.path.join(checkout, "scripts"))
                shutil.copyfile(UPDATE, os.path.join(checkout, "scripts", "update.sh"))
                env = self._env(tmp, checkout, system=system)

                result = self._install(env)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"{checkout}/.git directory not found", result.stderr)
                self.assertNotIn(f"{checkout}/scripts/update.sh not found", result.stderr)
                self.assertIn(f"restore a complete Git checkout at {checkout}", result.stderr)
                self.assertIn("--no-update-timer", result.stderr)
                self.assertNotIn("AGENT_RELAY_DIR=", result.stderr)
                for path in ("Library/LaunchAgents", ".config/systemd/user",
                             ".local/state/agent-relay"):
                    self.assertFalse(os.path.exists(os.path.join(tmp, path)), path)
                self.assertEqual(self._take_log(tmp), [])

    def test_gitfile_checkout_refusal_names_the_unsupported_layout_without_effects(self):
        for system in ("Darwin", "Linux"):
            with self.subTest(system=system), tempfile.TemporaryDirectory() as tmp:
                seed = init_repo(os.path.join(tmp, "seed"))
                self._fake_checkout(seed, release_check=False)
                os.makedirs(os.path.join(seed, "scripts"))
                shutil.copyfile(UPDATE, os.path.join(seed, "scripts", "update.sh"))
                advance_repo(seed, "partial source with updater")
                checkout = os.path.join(tmp, "linked checkout")
                subprocess.run(["git", "-C", seed, "worktree", "add", "-qb", "linked", checkout],
                               check=True, capture_output=True, text=True)
                gitfile = os.path.join(checkout, ".git")
                with open(gitfile, "rb") as handle:
                    original = handle.read()
                env = self._env(tmp, checkout, system=system)

                result = self._install(env)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"{checkout}/.git is a file", result.stderr)
                self.assertIn("this updater requires a .git directory", result.stderr)
                self.assertNotIn(f"{checkout}/.git directory not found", result.stderr)
                self.assertNotIn(f"{checkout}/scripts/update.sh not found", result.stderr)
                self.assertNotIn("AGENT_RELAY_DIR=", result.stderr)
                self.assertIn(f"restore a complete Git checkout at {checkout}", result.stderr)
                self.assertIn("--no-update-timer", result.stderr)
                with open(gitfile, "rb") as handle:
                    self.assertEqual(handle.read(), original)
                status = subprocess.run(["git", "-C", checkout, "status", "--porcelain"],
                                        check=True, capture_output=True, text=True)
                self.assertEqual(status.stdout, "")
                for path in ("Library/LaunchAgents", ".config/systemd/user",
                             ".local/state/agent-relay"):
                    self.assertFalse(os.path.exists(os.path.join(tmp, path)), path)
                self.assertEqual(self._take_log(tmp), [])

    def test_printed_checker_remedy_refreshes_the_named_checkout_without_restarting(self):
        for system, relative in (("Darwin", False), ("Linux", False), ("Linux", True)):
            with self.subTest(system=system, relative=relative), tempfile.TemporaryDirectory() as tmp:
                seed = init_repo(os.path.join(tmp, "seed"))
                os.makedirs(os.path.join(seed, "scripts"))
                shutil.copyfile(UPDATE, os.path.join(seed, "scripts", "update.sh"))
                self._fake_checkout(seed, release_check=False)
                advance_repo(seed, "installer and updater")
                checkout = clone_repo(seed, os.path.join(tmp, "check out's $data"))
                target = os.path.relpath(checkout, ROOT) if relative else checkout
                env = self._env(tmp, target, system=system)
                checker = os.path.join(seed, "src", "release_discovery.py")
                with open(checker, "w", encoding="utf-8") as handle:
                    handle.write("# restored by the remote update\n")
                advance_repo(seed, "restore release checker")

                result = self._install(env)
                self.assertNotEqual(result.returncode, 0)
                commands = [line.strip() for line in result.stderr.splitlines()
                            if line.strip().startswith("AGENT_RELAY_DIR=")]
                self.assertEqual(len(commands), 1, result.stderr)
                self.assertEqual(self._take_log(tmp), [])
                health, port = start_http_server(
                    lambda request: send_json(request, 200,
                                              {"ok": True, "active": 0, "queued": 0}))
                try:
                    # Execute the printed remedy from elsewhere, without relying on
                    # the target variable passed to the installer by its caller.
                    command_env = {**env, "A2A_RELAY_PORT": str(port)}
                    command_env.pop("AGENT_RELAY_DIR")
                    run_dir = os.path.join(tmp, "unrelated", "nested")
                    os.makedirs(run_dir)
                    refreshed = subprocess.run(
                        ["bash", "-c", commands[0]], cwd=run_dir, env=command_env,
                        capture_output=True, text=True, timeout=30)
                    self.assertEqual(refreshed.returncode, 0,
                                     refreshed.stdout + refreshed.stderr)
                finally:
                    stop_http_server(health)
                with open(os.path.join(checkout, "src", "release_discovery.py"),
                          encoding="utf-8") as handle:
                    self.assertEqual(handle.read(), "# restored by the remote update\n")
                self.assertFalse(os.path.exists(os.path.join(tmp, ".local", "share",
                                                            "agent-relay")))
                self.assertEqual(self._take_log(tmp), [], "the updater restarted a service")
                self.assertIs(UpdateScriptTests._status(checkout)["pendingRestart"], True)
                installed = self._install(env)
                self.assertEqual(installed.returncode, 0, installed.stderr)
                self.assertTrue(self._take_log(tmp), "the restored checkout was not installed")

    def test_server_only_checkout_installs_the_service_without_a_timer(self):
        """--no-update-timer is the opt-out for checkouts without the release
        checker on both service managers; only the relay service is installed."""
        for system in ("Darwin", "Linux"):
            with self.subTest(system=system):
                with tempfile.TemporaryDirectory() as tmp:
                    checkout = os.path.join(tmp, "checkout")
                    env = self._env(tmp, checkout, system=system)
                    self._fake_checkout(checkout, release_check=False)

                    result = self._install(env, "--no-update-timer")
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn("no release-check timer installed", result.stdout)
                    if system == "Darwin":
                        agents = os.path.join(tmp, "Library", "LaunchAgents")
                        self.assertEqual(os.listdir(agents),
                                         ["com.agent-relay.plist"])
                    else:
                        units = os.path.join(tmp, ".config", "systemd", "user")
                        self.assertEqual(os.listdir(units),
                                         ["agent-relay.service"])

    def test_uninstall_from_a_server_only_checkout_reports_nothing_installed(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(tmp, "checkout")
            env = self._env(tmp, checkout)
            self._fake_checkout(checkout, release_check=False)

            result = self._install(env, "--uninstall")
            self.assertEqual(result.returncode, 0, result.stderr)
            # Nothing was installed: say so for both artifacts instead of going quiet.
            self.assertIn("relay service not installed (", result.stdout)
            self.assertIn("no release-check timer installed (", result.stdout)
            self.assertNotIn("removed the release-check timer", result.stdout)

    def test_timer_uses_metadata_only_checker_on_linux(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(tmp, "copy")
            env = self._env(tmp, checkout, system="Linux")
            self._fake_checkout(checkout)
            result = self._install(env)
            self.assertEqual(result.returncode, 0, result.stderr)
            unit = os.path.join(tmp, ".config", "systemd", "user", "agent-relay-update.service")
            with open(unit, encoding="utf-8") as handle:
                body = handle.read()
            service = self._systemd_section_for(body, "Service", "agent-relay-update.service")
            self.assertIn(("ExecStart",
                           f"{PYTHON} {checkout}/src/release_discovery.py --cache-offer"),
                          service)
            self.assertNotIn("scripts/update.sh", body)
            # The description says what the oneshot really does: a release check
            # that only caches metadata, asserted structurally on the Unit section.
            unit_section = self._systemd_section_for(body, "Unit", "agent-relay-update.service")
            self.assertIn(("Description", "agent-relay metadata-only release check"),
                          unit_section)

    def test_checker_units_carry_no_relay_environment_while_the_relay_keeps_its_configuration(self):
        """The release-check units get only PATH: no A2A_RELAY_PORT and no
        AGENT_RELAY_DIR, on both service managers, while the relay service's own
        units keep the port and the checkout as before."""
        for system in ("Darwin", "Linux"):
            with self.subTest(system=system):
                with tempfile.TemporaryDirectory() as tmp:
                    checkout = os.path.join(tmp, "checkout")
                    env = self._env(tmp, checkout, system=system)
                    self._fake_checkout(checkout)
                    self.assertEqual(self._install(env, "--with-update-timer").returncode, 0,
                                     "install failed")
                    if system == "Darwin":
                        with open(os.path.join(
                                tmp, "Library", "LaunchAgents", "com.agent-relay.plist"),
                                  "rb") as handle:
                            relay = plistlib.load(handle)
                        self.assertEqual(relay["EnvironmentVariables"]["A2A_RELAY_PORT"],
                                         "43124")
                        self.assertEqual(relay["WorkingDirectory"], checkout)
                        checker = [("Environment", f"{name}={value}") for name, value
                                   in self._read_update_plist(tmp)["EnvironmentVariables"].items()]
                    else:
                        units = os.path.join(tmp, ".config", "systemd", "user")
                        with open(os.path.join(units, "agent-relay.service"),
                                  encoding="utf-8") as handle:
                            relay = self._systemd_section_for(
                                handle.read(), "Service", "agent-relay.service")
                        self.assertIn(("Environment", "A2A_RELAY_PORT=43124"), relay)
                        with open(os.path.join(units, "agent-relay-update.service"),
                                  encoding="utf-8") as handle:
                            checker = self._systemd_section_for(
                                handle.read(), "Service", "agent-relay-update.service")
                    self.assertEqual([name for name, _ in checker
                                      if name == "Environment"], ["Environment"])
                    self.assertTrue([value for name, value in checker
                                     if name == "Environment" and value.startswith("PATH=")],
                                    "checker unit must set PATH")
                    self.assertFalse([value for name, value in checker
                                      if name == "Environment"
                                      and ("A2A_RELAY_PORT" in value
                                           or "AGENT_RELAY_DIR" in value)])


class DeployedRevisionTests(unittest.TestCase):
    """The relay reports the commit of the checkout it runs from, so a stale
    install is visible without reading git."""

    @staticmethod
    def _checkout(tmp):
        """A git checkout holding the relay's modules, with a fixed commit date."""
        repo = init_repo(os.path.join(tmp, "checkout"), commits=0)
        os.makedirs(os.path.join(repo, "src"))
        source = os.path.dirname(SERVER)
        for name in sorted(os.listdir(source)):
            if name.endswith(".py"):
                shutil.copy(os.path.join(source, name), os.path.join(repo, "src", name))
        env = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.com",
               "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.com",
               "GIT_COMMITTER_DATE": REVISION_DATE}
        for args in (("add", "."), ("commit", "-qm", "dated")):
            subprocess.run(["git", *args], cwd=repo, env=env, check=True,
                           capture_output=True, text=True)
        return repo

    def test_reads_the_commit_and_its_date_from_a_git_checkout(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = self._checkout(tmp)
            head = subprocess.run(["git", "rev-parse", "HEAD"], cwd=repo, check=True,
                                  capture_output=True, text=True).stdout.strip()
            revision = server.deployed_revision(repo)
            self.assertEqual(revision["commit"], head)
            self.assertEqual(len(head), 40)
            self.assertGreaterEqual(len(revision["short"]), 7)
            self.assertTrue(head.startswith(revision["short"]))
            self.assertEqual(revision["date"], REVISION_DATE)

    def test_reports_unknown_outside_a_git_checkout(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.assertEqual(server.deployed_revision(tmp), UNKNOWN_REVISION)
            # A folder inside someone else's repository is not itself a checkout.
            repo = self._checkout(tmp)
            self.assertEqual(server.deployed_revision(os.path.join(repo, "src")),
                             UNKNOWN_REVISION)

    def test_reports_unknown_when_git_is_missing_hangs_or_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = self._checkout(tmp)
            for failure in (FileNotFoundError("git"), subprocess.TimeoutExpired("git", 5)):
                with mock.patch.object(server.subprocess, "run", side_effect=failure):
                    self.assertEqual(server.deployed_revision(repo), UNKNOWN_REVISION)
            # A repository with no commit makes git exit non-zero.
            empty = init_repo(os.path.join(tmp, "empty"), commits=0)
            self.assertEqual(server.deployed_revision(empty), UNKNOWN_REVISION)

    def test_reports_unknown_when_git_exits_non_zero_even_with_plausible_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = self._checkout(tmp)
            stubs = os.path.join(tmp, "stubs")
            os.makedirs(stubs)
            stub = os.path.join(stubs, "git")
            with open(stub, "w", encoding="utf-8") as handle:
                handle.write("#!/bin/sh\necho 0123456789abcdef0123456789abcdef01234567\n"
                             "echo 0123456\necho 2026-09-23T10:00:00+05:30\nexit 1\n")
            os.chmod(stub, 0o755)
            # The relay never looks git up on PATH, so the stub is reached through the owner's override.
            with mock.patch.object(server, "TRUSTED_GIT", stub):
                self.assertEqual(server.deployed_revision(repo), UNKNOWN_REVISION)

    def test_runs_the_trusted_git_and_never_one_planted_on_path_or_in_the_home_config(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = self._checkout(tmp)
            head = subprocess.run(["git", "rev-parse", "HEAD"], cwd=repo, check=True,
                                  capture_output=True, text=True).stdout.strip()
            planted, home = os.path.join(tmp, "planted"), os.path.join(tmp, "home")
            os.makedirs(planted)
            os.makedirs(home)
            marker = os.path.join(tmp, "ran")
            with open(os.path.join(planted, "git"), "w", encoding="utf-8") as handle:
                handle.write(f'#!/bin/sh\necho ran > "{marker}"\nexit 1\n')
            os.chmod(os.path.join(planted, "git"), 0o755)
            with open(os.path.join(home, ".gitconfig"), "w", encoding="utf-8") as handle:
                handle.write("[core\n\tfsmonitor = /nonexistent\n")  # git dies on it when it reads it
            with mock.patch.dict(os.environ, {"PATH": f"{planted}:{os.environ['PATH']}", "HOME": home}):
                revision = server.deployed_revision(repo)
            self.assertFalse(os.path.exists(marker), "a git found through PATH ran at startup")
            self.assertEqual(revision["commit"], head)

    def test_reports_unknown_when_the_relay_has_no_trusted_git(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = self._checkout(tmp)
            with mock.patch.object(server, "TRUSTED_GIT", None), \
                    mock.patch.object(server.subprocess, "run") as run:
                self.assertEqual(server.deployed_revision(repo), UNKNOWN_REVISION)
            run.assert_not_called()

    def test_a_running_relay_and_its_mcp_list_agents_report_the_revision(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = self._checkout(tmp)
            head = subprocess.run(["git", "rev-parse", "HEAD"], cwd=repo, check=True,
                                  capture_output=True, text=True).stdout.strip()
            relay = Relay({"id": "echo", "command": PYTHON, "args": ["-c", "print(1)"]},
                          server=os.path.join(repo, "src", "server.py"))
            client = McpClient(relay.base)
            try:
                health = relay.request("GET", "/healthz", token=None)[1]
                self.assertEqual(health["revision"]["commit"], head)
                self.assertEqual(health["revision"]["date"], REVISION_DATE)
                listing = relay.request("GET", "/v1/agents")[1]
                self.assertEqual(listing["revision"], health["revision"])
                listed = client.call_tool("list_agents", {})["structuredContent"]
                self.assertEqual(listed["revision"], health["revision"])
            finally:
                client.close()
                relay.close()

    def test_a_relay_outside_a_git_checkout_still_starts_and_reports_unknown(self):
        with tempfile.TemporaryDirectory() as tmp:
            os.makedirs(os.path.join(tmp, "src"))
            source = os.path.dirname(SERVER)
            for name in sorted(os.listdir(source)):
                if name.endswith(".py"):
                    shutil.copy(os.path.join(source, name), os.path.join(tmp, "src", name))
            relay = Relay({"id": "echo", "command": PYTHON, "args": ["-c", "print(1)"]},
                          server=os.path.join(tmp, "src", "server.py"))
            try:
                health = relay.request("GET", "/healthz", token=None)[1]
                self.assertEqual(health["revision"], UNKNOWN_REVISION)
                self.assertEqual(relay.request("GET", "/v1/agents")[1]["revision"],
                                 UNKNOWN_REVISION)
            finally:
                relay.close()

    def test_healthz_reports_the_last_update_attempt_or_none(self):
        """A deferred restart or a failed pull is visible from the running relay,
        and an install that has never run the script reports no attempt."""
        with tempfile.TemporaryDirectory() as tmp:
            repo = self._checkout(tmp)
            relay = Relay({"id": "echo", "command": PYTHON, "args": ["-c", "print(1)"]},
                          server=os.path.join(repo, "src", "server.py"))
            try:
                health = relay.request("GET", "/healthz", token=None)[1]
                self.assertIsNone(health["update"])

                status = os.path.join(repo, ".git", "agent-relay-update-status.json")
                with open(status, "w", encoding="utf-8") as handle:
                    json.dump({"at": "2026-11-08T07:11:04Z", "outcome": "updated",
                               "from": "a" * 40, "to": "b" * 40, "pendingRestart": True,
                               "notPartOfTheRecord": "dropped"}, handle)
                health = relay.request("GET", "/healthz", token=None)[1]
                self.assertEqual(health["update"],
                                 {"at": "2026-11-08T07:11:04Z", "outcome": "updated",
                                  "from": "a" * 40, "to": "b" * 40, "pendingRestart": True})
            finally:
                relay.close()

    def test_healthz_answers_with_no_attempt_when_the_record_is_a_special_file(self):
        """Only a plain regular file is opened: a FIFO would block forever and take
        a /healthz thread with it, so the request must still answer within its timeout."""
        for place in ("fifo", "directory"):
            with self.subTest(place=place):
                with tempfile.TemporaryDirectory() as tmp:
                    repo = self._checkout(tmp)
                    status = os.path.join(repo, ".git", "agent-relay-update-status.json")
                    if place == "fifo":
                        os.mkfifo(status)
                    else:
                        os.makedirs(status)
                    relay = Relay({"id": "echo", "command": PYTHON, "args": ["-c", "print(1)"]},
                                  server=os.path.join(repo, "src", "server.py"))
                    try:
                        with urlrequest.urlopen(f"{relay.base}/healthz", timeout=5) as response:
                            health = json.loads(response.read().decode("utf-8"))
                        self.assertEqual(response.status, 200)
                        self.assertIs(health["ok"], True)
                        self.assertIsNone(health["update"])
                    finally:
                        relay.close()


class HealthzCountsTests(unittest.TestCase):
    def test_healthz_reports_active_and_queued(self):
        relay = Relay({"id": "slow", "command": PYTHON,
                       "args": ["-c", "import time; time.sleep(30)"]},
                      env={"A2A_RELAY_MAX_ACTIVE": "1"})
        try:
            relay.submit(agentId="slow", input="one")
            relay.submit(agentId="slow", input="two")
            with urlrequest.urlopen(f"{relay.base}/healthz", timeout=5) as response:
                health = json.loads(response.read().decode("utf-8"))
            self.assertEqual(health["active"], 1)
            self.assertEqual(health["queued"], 1)
        finally:
            relay.close()


if __name__ == "__main__":
    unittest.main()
