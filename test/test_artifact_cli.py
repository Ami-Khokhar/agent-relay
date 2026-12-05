"""Follow-up coverage for the artifact CLI: URL handling and wait semantics.

Covers the CLI-side findings of #410 and #425, plus `--new`, detach resolution
and the handle grammar from #412/#420.
"""
from __future__ import annotations

import io
import json
import os
import subprocess
import sys
import unittest
from types import SimpleNamespace
from unittest import mock

try:
    from test_artifacts import PAGE, PYTHON, ROOT, Artifacts
except ImportError:  # pragma: no cover - direct module run
    from test.test_artifacts import PAGE, PYTHON, ROOT, Artifacts

SRC = os.path.join(ROOT, "src")
if SRC not in sys.path:
    sys.path.insert(0, SRC)

import artifact_cli  # noqa: E402

CLI = os.path.join(SRC, "artifact_cli.py")


class ArtifactCliTests(unittest.TestCase):
    def setUp(self):
        self.service = Artifacts()

    def tearDown(self):
        self.service.stop()

    def publish(self, **extra):
        status, body = self.service.json(
            "POST", "/v1/publish", {"html": PAGE, "title": "Quarterly review", **extra})
        self.assertEqual(status, 201, body)
        return body

    def test_base_url_uses_the_server_environment_and_fills_the_port(self):
        with mock.patch.dict(os.environ, {"AGENT_ARTIFACTS_PORT": "5050",
                                          "AGENT_ARTIFACTS_HOST": "127.0.0.1",
                                          "AGENT_ARTIFACTS_URL": ""}):
            self.assertEqual(artifact_cli.base_url(), "http://127.0.0.1:5050")
        with mock.patch.dict(os.environ, {"AGENT_ARTIFACTS_URL": "http://127.0.0.1",
                                          "AGENT_ARTIFACTS_PORT": ""}):
            self.assertEqual(artifact_cli.base_url(), "http://127.0.0.1:43126")
        with mock.patch.dict(os.environ, {"AGENT_ARTIFACTS_URL": "http://127.0.0.1:abc"}):
            with self.assertRaises(SystemExit):
                artifact_cli.base_url()
        with mock.patch.dict(os.environ, {"AGENT_ARTIFACTS_URL": "https://artifacts.example.com"}):
            self.assertEqual(artifact_cli.base_url(), "https://artifacts.example.com")
        with mock.patch.dict(os.environ, {"AGENT_ARTIFACTS_URL": "",
                                          "AGENT_ARTIFACTS_PORT": "abc"}):
            with self.assertRaises(SystemExit):
                artifact_cli.base_url()

    def test_open_failure_is_written_to_stderr_with_json_output(self):
        args = SimpleNamespace(slug="demo", raw=False, json=True)
        out, err = io.StringIO(), io.StringIO()
        with mock.patch.object(artifact_cli, "ensure_server"), \
                mock.patch.object(artifact_cli, "call",
                                  return_value={"url": "http://127.0.0.1/a/demo"}), \
                mock.patch.object(artifact_cli.subprocess, "run",
                                  side_effect=OSError("no opener")), \
                mock.patch("sys.stdout", out), mock.patch("sys.stderr", err):
            artifact_cli.cmd_open(args)
        self.assertEqual(json.loads(out.getvalue())["url"], "http://127.0.0.1/a/demo")
        self.assertIn("could not open a browser", err.getvalue())

    def test_attach_new_does_not_borrow_the_ambient_session(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        env = {**os.environ, "AGENT_ARTIFACTS_URL": self.service.base,
               "AGENT_ARTIFACTS_DIR": self.service.dir,
               "AGENT_ARTIFACTS_AS": "@codex", "AGENT_ARTIFACTS_SESSION": "s-ambient"}
        result = subprocess.run(
            [PYTHON, CLI, "attach", artifact["slug"], "--new", "--json"],
            cwd=ROOT, env=env, capture_output=True, text=True, timeout=40)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotEqual(json.loads(result.stdout)["session"]["id"], "s-ambient")

    def test_inbox_clamps_a_negative_wait(self):
        artifact = self.publish()
        claimed = json.loads(self.service.cli(
            "inbox", artifact["slug"], "--as", "@pi-deepseek", "--wait", "-1", "--json"))
        self.assertEqual(claimed["comments"], [])
        self.assertEqual(claimed["handle"], "@pi-deepseek")

    def test_wait_with_zero_timeout_still_polls_once(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        status, comment = self.service.json(
            "POST", f"/v1/artifacts/{artifact['slug']}/comments",
            {"body": "@codex please look"})
        self.assertEqual(status, 201)
        arrived = json.loads(self.service.cli(
            "wait", artifact["slug"], "--as", "@codex", "--timeout", "0", "--json"))
        self.assertEqual([item["id"] for item in arrived["comments"]], [comment["id"]])
        self.assertIn("within 0s", self.service.cli(
            "wait", artifact["slug"], "--as", "@codex", "--timeout", "-1"))

    def test_detach_prefers_the_attached_session_over_the_origin(self):
        artifact = self.publish(**{"as": "@codex"})
        slug = artifact["slug"]
        attached = json.loads(self.service.cli(
            "attach", slug, "--as", "@codex", "--json"))
        self.assertEqual(attached["session"]["role"], "attached")
        detached = json.loads(self.service.cli("detach", slug, "--as", "@codex", "--json"))
        self.assertEqual([item["id"] for item in detached["detached"]],
                         [attached["session"]["id"]])
        self.assertEqual([item["id"] for item in detached["sessions"]],
                         [artifact["session"]], "the publishing session survives")

    def test_attach_new_is_remembered_for_a_later_detach(self):
        artifact = self.publish(**{"as": "@codex"})
        slug = artifact["slug"]
        attached = json.loads(self.service.cli("attach", slug, "--as", "@codex", "--new", "--json"))
        self.assertNotEqual(attached["session"]["id"], artifact["session"])
        detached = json.loads(self.service.cli("detach", slug, "--as", "@codex", "--json"))
        self.assertEqual([item["id"] for item in detached["detached"]],
                         [attached["session"]["id"]])
        self.assertEqual([item["id"] for item in detached["sessions"]],
                         [artifact["session"]], "the publishing session survives")

    def test_attach_rejects_a_handle_a_mention_cannot_reach(self):
        artifact = self.publish()
        env = {**os.environ, "AGENT_ARTIFACTS_URL": self.service.base,
               "AGENT_ARTIFACTS_DIR": self.service.dir}
        result = subprocess.run(
            [PYTHON, CLI, "attach", artifact["slug"], "--as", "@codex."],
            cwd=ROOT, env=env, capture_output=True, text=True, timeout=40)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("invalid handle", result.stderr)


if __name__ == "__main__":
    unittest.main()
