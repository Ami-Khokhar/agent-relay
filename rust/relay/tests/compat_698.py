#!/usr/bin/env python3
"""Cross-runtime compatibility checks for team worktrees and history exports."""
import hashlib
import shutil
import subprocess
import sys
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "src"))
from team_history import export_run_history
from team_worktrees import checkpoint_for, provision_edit_worktree
from teams import TeamStore


class TeamCompatibility698(unittest.TestCase):
    def setUp(self):
        import service
        self.relay = service.ServiceTest("runTest")
        self.relay.setUp()
        self.addCleanup(self.relay.doCleanups)
        self.git = shutil.which("git")
        if not self.git:
            self.skipTest("git is required for team compatibility integration tests")

    def test_team_compat_698_worktree_can_be_reused_and_checkpointed_by_legacy(self):
        relay = self.relay
        relay.init_dispatch_repo()
        store = TeamStore(Path(relay.tmp.name) / "teams.sqlite3")
        run = store.create_run("Cross-runtime worktree", "lead", [
            {"id": "codex", "agentId": "team-worker"},
        ])
        run_id = run["id"]
        assignment = store.assign(run_id, "lead", "codex", "edit")
        store.set_phase(run_id, "lead", "specification", "Approved", approved=True)
        store.set_phase(run_id, "lead", "build")
        status, result = relay.request("POST", "/v1/teams/" + run_id + "/dispatch", {
            "assignmentId": assignment,
            "sourceRepo": str(relay.source_repo),
            "baseCommit": relay.source_commit,
        })
        self.assertIn(status, (200, 202), result)

        legacy = provision_edit_worktree(
            str(relay.source_repo), relay.tmp.name, run_id, "codex",
            relay.source_commit, self.git,
        )
        native_tree = (Path(relay.tmp.name) / "worktrees" /
                       hashlib.sha256(run_id.encode()).hexdigest()[:20] /
                       hashlib.sha256(b"codex").hexdigest()[:20])
        self.assertEqual(Path(legacy["cwd"]), native_tree)
        self.assertTrue(native_tree.is_dir())
        self.assertEqual(subprocess.check_output(
            [self.git, "-C", legacy["cwd"], "rev-parse", "HEAD"], text=True
        ).strip(), relay.source_commit)

        checkpoint_file = Path(legacy["cwd"]) / "compatibility-proof.txt"
        checkpoint_file.write_text("written through shared native worktree\n")
        subprocess.run([self.git, "-C", legacy["cwd"], "add", "compatibility-proof.txt"], check=True)
        subprocess.run([self.git, "-C", legacy["cwd"], "-c", "user.name=Test",
                        "-c", "user.email=test@localhost", "commit", "-qm", "checkpoint"], check=True)
        point = checkpoint_for({
            "source_repo": str(relay.source_repo),
            "base_commit": relay.source_commit,
            "branch": legacy["branch"],
            "worktree": legacy["cwd"],
        }, self.git)
        self.assertEqual(point["changed"], ["compatibility-proof.txt"])
        self.assertEqual(point["unsafe"], [])

        # Provision through the legacy API first, then let native dispatch reuse it.
        legacy_run = store.create_run("Legacy-first worktree", "lead", [
            {"id": "codex", "agentId": "team-worker"},
        ])
        legacy_assignment = store.assign(legacy_run["id"], "lead", "codex", "edit")
        store.set_phase(legacy_run["id"], "lead", "specification", "Approved", approved=True)
        store.set_phase(legacy_run["id"], "lead", "build")
        legacy_first = provision_edit_worktree(
            str(relay.source_repo), relay.tmp.name, legacy_run["id"], "codex",
            relay.source_commit, self.git,
        )
        status, reused = relay.request("POST", "/v1/teams/" + legacy_run["id"] + "/dispatch", {
            "assignmentId": legacy_assignment,
            "sourceRepo": str(relay.source_repo),
            "baseCommit": relay.source_commit,
        })
        self.assertIn(status, (200, 202), reused)
        self.assertTrue(Path(legacy_first["cwd"]).is_dir())
        self.assertEqual(subprocess.check_output(
            [self.git, "-C", legacy_first["cwd"], "rev-parse", "HEAD"], text=True
        ).strip(), relay.source_commit)

    def test_team_compat_698_native_refuses_legacy_history_linked_worktree_safely(self):
        relay = self.relay
        seed = Path(relay.tmp.name) / "history-seed"
        history_repo = Path(relay.tmp.name) / "team-history"
        seed.mkdir()
        subprocess.run([self.git, "-C", str(seed), "init", "--quiet"], check=True)
        (seed / "seed.txt").write_text("seed\n")
        subprocess.run([self.git, "-C", str(seed), "add", "seed.txt"], check=True)
        subprocess.run([self.git, "-C", str(seed), "-c", "user.name=Test",
                        "-c", "user.email=test@localhost", "commit", "-qm", "seed"], check=True)
        subprocess.run([self.git, "-C", str(seed), "worktree", "add", "--quiet", "--detach",
                        str(history_repo), "HEAD"], check=True)
        self.assertTrue((history_repo / ".git").is_file())

        # A linked worktree shares refs with the seed checkout, so native history
        # export keeps its dedicated-repository guard and must not write here.
        store = TeamStore(Path(relay.tmp.name) / "teams.sqlite3")
        run = store.create_run("Linked history repo", "lead", [{"id": "codex"}])
        legacy = export_run_history(store, run["id"], history_repo, self.git)
        self.assertTrue(legacy["changed"])
        before = subprocess.check_output(
            [self.git, "-C", str(history_repo), "rev-parse", "HEAD"], text=True
        ).strip()
        status, refused = relay.request("POST", "/v1/teams/" + run["id"] + "/history", {})
        self.assertEqual(status, 500, refused)
        self.assertEqual(refused["error"], "history_export_failed")
        after = subprocess.check_output(
            [self.git, "-C", str(history_repo), "rev-parse", "HEAD"], text=True
        ).strip()
        self.assertEqual(after, before)
        self.assertEqual(subprocess.check_output(
            [self.git, "-C", str(history_repo), "status", "--porcelain"], text=True
        ), "")

    def test_team_compat_698_native_rejects_arbitrary_history_gitfile(self):
        relay = self.relay
        history_repo = Path(relay.tmp.name) / "team-history"
        history_repo.mkdir()
        marker = history_repo / ".git"
        marker.write_text("not a gitdir\n")
        store = TeamStore(Path(relay.tmp.name) / "teams.sqlite3")
        run = store.create_run("Invalid git marker", "lead", [{"id": "codex"}])
        status, refused = relay.request("POST", "/v1/teams/" + run["id"] + "/history", {})
        self.assertEqual(status, 500, refused)
        self.assertEqual(refused["error"], "history_export_failed")
        self.assertEqual(marker.read_text(), "not a gitdir\n")
        self.assertEqual(list(history_repo.iterdir()), [marker])

    def test_team_compat_698_history_export_is_an_idempotent_legacy_round_trip(self):
        relay = self.relay
        store = TeamStore(Path(relay.tmp.name) / "teams.sqlite3")
        run = store.create_run("Cross-runtime history", "lead", [{"id": "codex"}])
        run_id = run["id"]
        store.set_phase(run_id, "lead", "specification", "Approved spec", approved=True)
        thread = store.post_message(run_id, "lead", "codex", "private transcript sentinel")
        store.conclude(run_id, "lead", thread, "Keep the evidence", "Reviewed decision", action="proceed")
        store.add_artifact(run_id, "lead", "review", "Review proof", "https://local.invalid/review")

        status, native = relay.request("POST", "/v1/teams/" + run_id + "/history", {})
        self.assertEqual(status, 200, native)
        history_repo = Path(relay.tmp.name) / "team-history"
        legacy = export_run_history(store, run_id, history_repo, self.git)
        self.assertFalse(legacy["changed"])
        self.assertEqual(legacy["commit"], native["commit"])
        self.assertEqual(legacy["paths"], native["paths"])
        committed = subprocess.check_output(
            [self.git, "-C", str(history_repo), "show", native["commit"]], text=True
        )
        self.assertIn("Approved spec", committed)
        self.assertIn("Reviewed decision", committed)
        self.assertNotIn("private transcript sentinel", committed)

        # Export another run from Python first and prove native can read/reuse it.
        legacy_run = store.create_run("Legacy-first history", "lead", [{"id": "codex"}])
        store.set_phase(legacy_run["id"], "lead", "specification", "Legacy approved spec", approved=True)
        legacy_first = export_run_history(store, legacy_run["id"], history_repo, self.git)
        status, reused = relay.request("POST", "/v1/teams/" + legacy_run["id"] + "/history", {})
        self.assertEqual(status, 200, reused)
        self.assertFalse(reused["changed"])
        self.assertEqual(reused["commit"], legacy_first["commit"])
        self.assertEqual(reused["paths"], legacy_first["paths"])


if __name__ == "__main__":
    unittest.main()
