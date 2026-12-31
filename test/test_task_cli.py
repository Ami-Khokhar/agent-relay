"""End-to-end tests for the wrapper-free tasks CLI (waitMs=0, bounded wait, save-output, truncation)."""
import io
import json
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "src"))

import cli  # noqa: E402


class _FakeRelayHandler(BaseHTTPRequestHandler):
    tasks = {}
    last_requests = []

    def log_message(self, fmt, *args):
        pass

    def _send(self, code, payload):
        body = json.dumps(payload).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(length).decode("utf-8")) if length else {}
        self.last_requests.append(("POST", self.path, body))
        if self.path == "/v1/tasks":
            if "waitMs" in body and body["waitMs"] == 0:
                return self._send(400, {"error": "invalid_wait", "message": "waitMs must be >= 1"})
            tid = "task-nonblock" if "waitMs" not in body else "task-waited"
            task = {
                "id": tid,
                "agentId": body["agentId"],
                "status": "queued" if "waitMs" not in body else "completed",
            }
            if "waitMs" in body:
                task["output"] = f"echo:{body['input']}"
                task["outputTruncated"] = False
            self.tasks[tid] = task
            return self._send(202 if "waitMs" not in body else 200, task)
        return self._send(404, {"error": "not_found"})

    def do_GET(self):
        self.last_requests.append(("GET", self.path, None))
        if "waitMs=0" in self.path:
            return self._send(400, {"error": "invalid_wait", "message": "waitMs must be >= 1"})
        path_only = self.path.split("?", 1)[0]
        tid = path_only.rsplit("/", 1)[-1]
        task = self.tasks.get(tid)
        if task is None:
            return self._send(404, {"error": "not_found"})
        if "waitMs=" in self.path and task["status"] == "queued":
            task = dict(task, status="completed", output="full-report-body", outputTruncated=False)
            self.tasks[tid] = task
        return self._send(200, task)


class TaskCliTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = HTTPServer(("127.0.0.1", 0), _FakeRelayHandler)
        cls.port = cls.server.server_address[1]
        cls.thread = Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    def setUp(self):
        _FakeRelayHandler.tasks.clear()
        _FakeRelayHandler.last_requests.clear()

    def _run_cli(self, argv):
        out = io.StringIO()
        err = io.StringIO()
        env = {
            "AGENT_RELAY_URL": f"http://127.0.0.1:{self.port}",
            "AGENT_RELAY_TOKEN": "test-owner-token",
        }
        with mock.patch.dict(os.environ, env, clear=False):
            with redirect_stdout(out), redirect_stderr(err):
                code = cli.main(argv)
        return code, out.getvalue(), err.getvalue()

    def test_submit_and_status_with_wait_ms_zero_never_send_wait_ms_zero_on_wire(self):
        code, out, err = self._run_cli(["tasks", "submit", "--agent", "w", "--input", "hello", "--wait-ms", "0", "--json"])
        self.assertEqual(code, 0, err)
        submitted = json.loads(out)
        self.assertEqual(submitted["status"], "queued")
        self.assertEqual(submitted["id"], "task-nonblock")

        code, out, err = self._run_cli(["tasks", "status", "task-nonblock", "--wait-ms", "0", "--json"])
        self.assertEqual(code, 0, err)
        polled = json.loads(out)
        self.assertEqual(polled["status"], "queued")
        self.assertFalse(any("waitMs=0" in path for _, path, _ in _FakeRelayHandler.last_requests))

    def test_wait_and_save_output_writes_full_body_and_reports_truncation_false(self):
        _FakeRelayHandler.tasks["task-nonblock"] = {"id": "task-nonblock", "agentId": "w", "status": "queued"}
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "out.txt"
            code, out, err = self._run_cli(
                ["tasks", "wait", "task-nonblock", "--wait-ms", "5000", "--save-output", str(dest), "--json"]
            )
            self.assertEqual(code, 0, err)
            data = json.loads(out)
            self.assertEqual(data["status"], "completed")
            self.assertEqual(data["savedOutput"]["truncated"], False)
            self.assertEqual(data["savedOutput"]["bytesWritten"], len(b"full-report-body"))
            self.assertEqual(dest.read_text(encoding="utf-8"), "full-report-body")
            self.assertEqual(err, "")

    def test_save_output_reports_truncation_explicitly_in_json_and_stderr(self):
        _FakeRelayHandler.tasks["task-trunc"] = {
            "id": "task-trunc",
            "agentId": "w",
            "status": "completed",
            "output": "partial-body",
            "outputTruncated": True,
            "outputObjectId": "obj-123",
        }
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "trunc.txt"
            code, out, err = self._run_cli(["tasks", "save-output", "task-trunc", str(dest), "--json"])
            self.assertEqual(code, 0, err)
            data = json.loads(out)
            self.assertTrue(data["truncated"])
            self.assertEqual(data["outputObjectId"], "obj-123")
            self.assertEqual(dest.read_text(encoding="utf-8"), "partial-body")
            self.assertIn("truncated", err.lower())

    def test_save_output_uses_private_unique_temp_without_clobbering_sibling(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dest = root / "report.txt"
            sibling = root / ".report.txt.tmp"
            sibling.write_text("keep this file", encoding="utf-8")
            task = {"id": "task-save", "status": "completed", "output": "new report"}
            saved = cli._save_task_output(task, str(dest))
            self.assertEqual(dest.read_text(encoding="utf-8"), "new report")
            self.assertEqual(sibling.read_text(encoding="utf-8"), "keep this file")
            self.assertEqual(saved["bytesWritten"], len(b"new report"))

    def test_save_output_cleans_unique_temp_when_atomic_replace_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dest = root / "blocked"
            dest.mkdir()
            (dest / "keep.txt").write_text("keep", encoding="utf-8")
            with self.assertRaises(OSError):
                cli._save_task_output(
                    {"id": "task-save", "status": "completed", "output": "new report"},
                    str(dest),
                )
            self.assertEqual((dest / "keep.txt").read_text(encoding="utf-8"), "keep")
            self.assertEqual(list(root.glob(".blocked.*.tmp")), [])

    def test_negative_controls_for_missing_output_and_negative_wait(self):
        _FakeRelayHandler.tasks["task-queued"] = {"id": "task-queued", "agentId": "w", "status": "queued"}
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "never.txt"
            code, _, err = self._run_cli(["tasks", "save-output", "task-queued", str(dest)])
            self.assertEqual(code, 2)
            self.assertIn("has no output yet", err)
            self.assertFalse(dest.exists())

            code, _, err = self._run_cli(["tasks", "status", "task-queued", "--wait-ms", "-1"])
            self.assertEqual(code, 2)
            self.assertIn("--wait-ms", err)

    def test_submit_reads_prompt_from_input_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            prompt_file = Path(tmp) / "brief.txt"
            prompt_file.write_text("from-file-brief", encoding="utf-8")
            code, out, err = self._run_cli(
                ["tasks", "submit", "--agent", "w", "--input-file", str(prompt_file), "--wait-ms", "5000", "--json"]
            )
            self.assertEqual(code, 0, err)
            data = json.loads(out)
            self.assertEqual(data["output"], "echo:from-file-brief")


if __name__ == "__main__":
    unittest.main()
