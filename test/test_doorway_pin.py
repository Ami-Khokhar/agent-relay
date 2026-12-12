import json
import tempfile
import unittest
from pathlib import Path

from src import funnel_doorway as d


class PinApprovalTests(unittest.TestCase):
    def test_only_pinned_jobs_are_public_and_pin_change_voids_approval(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            path = root / "profiles.json"
            toy = {"agentId": "reader", "input": "check", "cwd": "/tmp"}
            pin = "a" * 64
            path.write_text(json.dumps({"local": toy, "check": dict(toy, doorwayPin=pin)}))
            profiles = d.profiles_at(root, isolated=True)
            self.assertEqual(list(profiles), ["check"])
            db = d.connect(":memory:")
            self.addCleanup(db.close)
            key = d.issue(db, "test", ["check"], profiles)
            principal = d.authenticate(db, "Bearer " + key, 10)
            job = d.dispatch_tool(db, principal, profiles, "submit_job",
                                  {"profile": "check", "requestId": "one"}, 10)["jobId"]
            _, (payload, digest) = d.inspect_job(db, profiles, job, 11)
            self.assertEqual(payload["doorwayPin"], pin)
            profiles["check"]["doorwayPin"] = "b" * 64
            with self.assertRaisesRegex(d.Refusal, "profile_changed"):
                d.approve(db, profiles, job, digest, None, 12)

    def test_invalid_pin_reference_or_workspace_fails_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for pin, cwd in [("latest", "/tmp"), ("a" * 64, "/")]:
                (root / "profiles.json").write_text(json.dumps({
                    "check": {"agentId": "reader", "input": "x", "cwd": cwd, "doorwayPin": pin}}))
                with self.assertRaises(d.Refusal):
                    d.profiles_at(root)

    def test_executable_content_is_pinned_even_with_preserved_metadata(self):
        import os
        from src.native_worker import registry_pin
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "fixture"
            binary.write_bytes(b"first")
            binary.chmod(0o700)
            agent = {"command": str(binary), "type": "command"}
            pin = registry_pin(agent, tmp)
            before = binary.stat()
            binary.write_bytes(b"other")
            os.utime(binary, ns=(before.st_atime_ns, before.st_mtime_ns))
            self.assertNotEqual(pin, registry_pin(agent, tmp))
