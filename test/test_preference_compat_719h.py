"""Compatibility of the shared delegation store with prior Python runtimes.

Rust persists the native-only ``notificationMode`` in a sibling native file,
never in the shared file prior Python releases read. These tests pin that
contract against real persisted files, including a legacy shared file that
already contains ``notificationMode`` (the pre-fix Rust output).
"""
import copy
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))
import delegation_preferences as prefs  # noqa: E402


def write_json(path, data):
    path.write_text(json.dumps(data), encoding="utf-8")


class PreferenceCompat719hTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.shared = Path(self.tmp.name) / "delegation.json"
        self.native = Path(self.tmp.name) / "delegation.native.json"
        self.old_env = os.environ.get("AGENT_RELAY_PREFERENCES_FILE")
        os.environ["AGENT_RELAY_PREFERENCES_FILE"] = str(self.shared)
        self.addCleanup(self._restore_env)

    def _restore_env(self):
        if self.old_env is None:
            os.environ.pop("AGENT_RELAY_PREFERENCES_FILE", None)
        else:
            os.environ["AGENT_RELAY_PREFERENCES_FILE"] = self.old_env

    def rust_layout(self):
        # What the fixed Rust writer persists after
        # `preferences set notificationMode failure` plus a concurrency set.
        write_json(self.shared, {
            "version": 1, "revision": 2, "history": [], "proposals": [],
            "policies": {"global": {"expiresAt": None, "changes": {"concurrency": 2}}}})
        write_json(self.native, {
            "version": 1,
            "policies": {"global": {"expiresAt": None,
                                    "changes": {"notificationMode": "failure"}}},
            "proposals": []})

    def test_rust_layout_shared_file_has_no_native_field_and_python_reads_it(self):
        self.rust_layout()
        shared_text = self.shared.read_text(encoding="utf-8")
        self.assertNotIn("notificationMode", shared_text)
        effective = prefs.effective()
        self.assertEqual(effective["concurrency"], 2)
        self.assertNotIn("notificationMode", effective)

    def test_python_write_preserves_native_sibling(self):
        self.rust_layout()
        prefs.set_policy({"retries": 5})
        shared = json.loads(self.shared.read_text(encoding="utf-8"))
        native = json.loads(self.native.read_text(encoding="utf-8"))
        self.assertEqual(shared["policies"]["global"]["changes"]["retries"], 5)
        self.assertEqual(shared["policies"]["global"]["changes"]["concurrency"], 2)
        self.assertNotIn("notificationMode", json.dumps(shared))
        self.assertEqual(
            native["policies"]["global"]["changes"]["notificationMode"], "failure")

    def test_python_reset_removes_native_policy_for_scope(self):
        self.rust_layout()
        prefs.reset_policy()
        native = json.loads(self.native.read_text(encoding="utf-8"))
        self.assertEqual(native["policies"], {})

    def test_legacy_shared_file_with_notification_mode_is_tolerated_and_migrated(self):
        write_json(self.shared, {
            "version": 1, "revision": 1, "history": [], "proposals": [],
            "policies": {"global": {"expiresAt": None, "changes": {
                "concurrency": 4, "notificationMode": "failure"}}}})
        # Reading must not crash (this raised ValueError: unknown preference
        # on the base revision).
        self.assertEqual(prefs.effective()["concurrency"], 4)
        prefs.set_policy({"retries": 3})
        shared = json.loads(self.shared.read_text(encoding="utf-8"))
        native = json.loads(self.native.read_text(encoding="utf-8"))
        self.assertNotIn("notificationMode", json.dumps(shared))
        self.assertEqual(shared["policies"]["global"]["changes"]["concurrency"], 4)
        self.assertEqual(
            native["policies"]["global"]["changes"]["notificationMode"], "failure")

    def test_legacy_native_only_policy_survives_python_write(self):
        write_json(self.shared, {
            "version": 1, "revision": 1, "history": [], "proposals": [],
            "policies": {"global": {"expiresAt": None, "changes": {
                "notificationMode": "silent"}}}})
        prefs.set_policy({"concurrency": 7})
        shared = json.loads(self.shared.read_text(encoding="utf-8"))
        native = json.loads(self.native.read_text(encoding="utf-8"))
        self.assertEqual(shared["policies"]["global"]["changes"], {"concurrency": 7})
        self.assertEqual(
            native["policies"]["global"]["changes"]["notificationMode"], "silent")

    def test_legacy_proposal_with_notification_mode(self):
        proposal = {"id": "p1", "status": "pending", "scope": "global",
                    "revision": 0, "reason": "quieter", "at": 1.0,
                    "changes": {"notificationMode": "failure", "retries": 2}}
        write_json(self.shared, {
            "version": 1, "revision": 0, "history": [], "proposals": [proposal],
            "policies": {}})
        listed = prefs.proposals()
        self.assertEqual([item["id"] for item in listed], ["p1"])
        with self.assertRaises(ValueError):
            prefs.approve("p1")
        with self.assertRaises(ValueError):
            prefs.preview("p1")
        prefs.dismiss("p1")
        shared = json.loads(self.shared.read_text(encoding="utf-8"))
        native = json.loads(self.native.read_text(encoding="utf-8"))
        self.assertEqual(shared["proposals"], [])
        self.assertEqual(native["proposals"][0]["id"], "p1")
        self.assertEqual(native["proposals"][0]["status"], "dismissed")
        self.assertEqual(
            native["proposals"][0]["changes"]["notificationMode"], "failure")

    def test_invalid_notification_mode_and_unknown_fields_still_rejected(self):
        for changes in ({"notificationMode": "sometimes"},
                        {"notificationMode": 1},
                        {"bogusPreference": 2}):
            with self.subTest(changes=changes):
                write_json(self.shared, {
                    "version": 1, "revision": 0, "history": [], "proposals": [],
                    "policies": {"global": {"expiresAt": None, "changes": changes}}})
                with self.assertRaises(ValueError):
                    prefs.effective()
        # New Python input still cannot set the native-only field.
        self.shared.unlink()
        with self.assertRaises(ValueError):
            prefs.set_policy({"notificationMode": "failure"})
        with self.assertRaises(ValueError):
            prefs.propose({"notificationMode": "failure"}, "reason")

    def test_malformed_native_file_rejected(self):
        self.rust_layout()
        self.native.write_text("{not json", encoding="utf-8")
        with self.assertRaises(ValueError):
            prefs.effective()

    def test_scopes_and_history_preserved_across_round_trip(self):
        self.rust_layout()
        prefs.set_policy({"concurrency": 9}, session_id="s1")
        prefs.set_policy({"retries": 4})
        shared = json.loads(self.shared.read_text(encoding="utf-8"))
        native = json.loads(self.native.read_text(encoding="utf-8"))
        self.assertIn("session:s1", shared["policies"])
        self.assertEqual(
            native["policies"]["global"]["changes"]["notificationMode"], "failure")
        self.assertTrue(shared["history"])
        scoped = prefs.effective(session_id="s1")
        self.assertEqual(scoped["concurrency"], 2)  # global caps narrower scope
        self.assertEqual(scoped["retries"], 4)

    def test_existing_native_proposal_is_invisible_but_preserved(self):
        self.rust_layout()
        proposal = {"id": "p9", "status": "pending", "scope": "global",
                    "revision": 2, "reason": "quieter", "at": 2.0,
                    "changes": {"notificationMode": "all"}}
        native = json.loads(self.native.read_text(encoding="utf-8"))
        native["proposals"] = [proposal]
        write_json(self.native, native)
        self.assertEqual(prefs.proposals(), [])
        prefs.set_policy({"retries": 1})
        native_after = json.loads(self.native.read_text(encoding="utf-8"))
        self.assertEqual(native_after["proposals"], [proposal])


if __name__ == "__main__":
    unittest.main()
