"""Behaviour of scripts/update.sh and the health endpoint it relies on."""
from __future__ import annotations

import json
import os
from pathlib import Path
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
                self.assertIn("run scripts/install-service.sh", result.stderr)
                self.assertEqual(before, subprocess.check_output(
                    ["git", "-C", checkout, "rev-parse", "HEAD"]))
                self.assertFalse((Path(checkout) / ".git/agent-relay-pending-restart").exists())
                self.assertFalse((Path(checkout) / ".git/agent-relay-update-status.json").exists())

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
