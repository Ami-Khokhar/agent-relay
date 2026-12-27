import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))
import delegation_preferences as prefs


class PreferencesTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = Path(self.temp.name) / "private" / "prefs.json"
        patch = mock.patch.dict(os.environ, {"AGENT_RELAY_PREFERENCES_FILE": str(self.path)})
        patch.start()
        self.addCleanup(patch.stop)

    def test_checkpoint_interval_defaults_to_900_seconds_15_minutes(self):
        self.assertEqual(prefs.effective()["checkpointIntervalSeconds"], 900)
        self.assertEqual(prefs.effective()["checkpointIntervalMinutes"], 15)
        prefs.set_policy({"checkpointIntervalSeconds": 60})
        self.assertEqual(prefs.effective()["checkpointIntervalSeconds"], 60)
        self.assertEqual(prefs.effective()["checkpointIntervalMinutes"], 1)
        with self.assertRaises(ValueError):
            prefs.set_policy({"checkpointIntervalSeconds": 5})

    def test_reads_do_not_create_state_and_return_defaults(self):
        self.assertFalse(prefs.configured())
        self.assertEqual(prefs.effective()["concurrency"], 3)
        self.assertEqual(prefs.history(), [])
        self.assertEqual(prefs.proposals(), [])
        self.assertFalse(self.path.parent.exists())

    def test_scopes_layer_and_global_limits_remain_hard(self):
        prefs.set_policy({"profile": "medium"})
        prefs.set_policy({"profile": "aggressive", "routing": {"light": "agent-a"}}, workspace=self.temp.name)
        prefs.set_policy({"maxTasks": 2}, session_id="session")
        result = prefs.effective(workspace=self.temp.name + "/.", session_id="session")
        self.assertEqual(result["concurrency"], 3)
        self.assertEqual(result["maxTasks"], 2)
        self.assertEqual(result["routing"]["light"], "agent-a")
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o600)
        prefs.reset_policy(workspace=self.temp.name)
        self.assertIsNone(prefs.effective(workspace=self.temp.name)["routing"]["light"])

    def test_matching_configuration_and_expiration(self):
        with mock.patch.object(prefs.time, "time", return_value=100):
            prefs.set_policy({"maxDepth": 0}, session_id="a")
            self.assertTrue(prefs.configured(session_id="a"))
            self.assertFalse(prefs.configured(session_id="b"))
        with mock.patch.object(prefs.time, "time", return_value=100 + 86400):
            self.assertFalse(prefs.configured(session_id="a"))
            self.assertEqual(prefs.effective(session_id="a")["maxDepth"], 1)

    def test_proposal_requires_approval_and_detects_stale_policy(self):
        p = prefs.propose({"profile": "aggressive"}, "need capacity")
        self.assertFalse(prefs.configured())
        self.assertEqual(prefs.effective()["concurrency"], 3)
        prefs.set_policy({"guidance": "review changes"})
        with self.assertRaisesRegex(ValueError, "stale"):
            prefs.approve(p["id"])
        prefs.dismiss(p["id"])
        p = prefs.propose({"profile": "aggressive"}, "need capacity")
        prefs.approve(p["id"])
        self.assertEqual(prefs.effective()["concurrency"], 6)
        with self.assertRaises(ValueError):
            prefs.approve(p["id"])

    def test_invalid_writes_do_not_create_file(self):
        for changes in ({"typo": 1}, {"profile": []}, {"concurrency": True},
                        {"routing": {"light": ""}}, {"maxDepth": -1}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                prefs.set_policy(changes)
        with self.assertRaises(ValueError):
            prefs.set_policy({"maxDepth": 1}, workspace="x", task_id="y")
        self.assertFalse(self.path.exists())

    def test_workspace_ceiling_and_proposal_preview(self):
        prefs.set_policy({"concurrency": 2}, workspace=self.temp.name)
        proposal = prefs.propose({"profile": "aggressive"}, "capacity", session_id="s")
        preview = prefs.preview(proposal["id"])
        self.assertEqual(preview["before"]["concurrency"], 3)
        self.assertEqual(preview["after"]["concurrency"], 6)
        prefs.approve(proposal["id"])
        self.assertEqual(prefs.effective(workspace=self.temp.name, session_id="s")["concurrency"], 2)

    def test_nested_workspace_inherits_and_preserves_each_ceiling(self):
        root = Path(self.temp.name)
        nested = root / "nested"
        prefs.set_policy({"concurrency": 2, "maxTasks": 5}, workspace=root)
        prefs.set_policy({"concurrency": 8, "maxTasks": 3}, workspace=nested)
        prefs.set_policy({"concurrency": 9, "maxTasks": 9}, task_id="t")
        result = prefs.resolved(workspace=nested / "child", task_id="t")
        self.assertEqual(result["concurrency"], 2)
        self.assertEqual(result["maxTasks"], 3)
        self.assertTrue(prefs.configured(workspace=nested / "child"))
        self.assertIsNone(prefs.resolved(workspace=root.parent / "unrelated"))

    def test_malformed_file_fails_loudly(self):
        self.path.parent.mkdir()
        self.path.write_text('{"version": 1, "policies": {}}')
        with self.assertRaisesRegex(ValueError, "invalid delegation preferences"):
            prefs.effective()

    def test_pending_proposals_report_staleness(self):
        first = prefs.propose({"concurrency": 2}, "first")
        prefs.set_policy({"concurrency": 1})
        second = prefs.propose({"concurrency": 1}, "second")
        pending = prefs.pending_proposals()
        self.assertEqual([(p["id"], p["stale"]) for p in pending],
                         [(first["id"], True), (second["id"], False)])
        prefs.dismiss(first["id"])
        self.assertEqual([p["id"] for p in prefs.pending_proposals()], [second["id"]])

    def test_invalid_scope_paths_and_long_ids_are_value_errors(self):
        for scope in ({"session_id": "x" * 129}, {"task_id": "x" * 129},
                      {"workspace": "~no_such_delegation_user/path"}):
            with self.subTest(scope=scope), self.assertRaises(ValueError):
                prefs.set_policy({"maxDepth": 0}, **scope)
        loop = Path(self.temp.name) / "loop"
        loop.symlink_to(loop)
        with self.assertRaises(ValueError):
            prefs.set_policy({"maxDepth": 0}, workspace=loop)

    def test_process_writes_do_not_lose_updates(self):
        src = str(Path(__file__).resolve().parents[1] / "src")
        code = ("import sys; sys.path.insert(0, sys.argv[1]); import delegation_preferences as p; "
                "p.set_policy({'guidance': sys.argv[2]}, session_id=sys.argv[2])")
        processes = [subprocess.Popen([sys.executable, "-c", code, src, str(i)]) for i in range(12)]
        for process in processes:
            self.assertEqual(process.wait(), 0)
        self.assertEqual(len(json.loads(self.path.read_text())["policies"]), 12)


if __name__ == "__main__":
    unittest.main()
