import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))
from team_history import TeamHistoryError, export_run_history
from teams import TeamStore


class TeamHistoryTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.store = TeamStore(self.root / "teams.sqlite")
        self.git = shutil.which("git")
        if not self.git:
            self.skipTest("git is required for local history integration tests")
        self.repo = self.root / "history"

    def tearDown(self):
        self.temp.cleanup()

    def test_exports_reviewable_selected_records_and_retrieves_them_at_sha(self):
        run = self.store.create_run("Build the project", "lead", [{"id": "worker"}])
        self.store.set_phase(run["id"], "lead", "specification", "Approved design", approved=True)
        thread = self.store.post_message(run["id"], "lead", "worker", "PRIVATE TRANSCRIPT bearer_secret")
        self.store.conclude(run["id"], "lead", thread, "Choose local storage", "It is durable", action="implement")
        self.store.add_artifact(run["id"], "lead", "review", "Review evidence", "https://local.example/review")
        result = export_run_history(self.store, run["id"], self.repo, self.git)

        self.assertTrue(result["changed"])
        self.assertEqual(len(result["commit"]), 40)
        self.assertIn("runs/{}/specification.md".format(run["id"]), result["paths"])
        self.assertIn("runs/{}/decisions.json".format(run["id"]), result["paths"])
        self.assertIn("runs/{}/artifacts.json".format(run["id"]), result["paths"])
        artifacts = json.loads((self.repo / "runs" / run["id"] / "artifacts.json").read_text())
        self.assertEqual([item["title"] for item in artifacts], ["Review evidence"])
        shown = subprocess.check_output([self.git, "-C", str(self.repo), "show", result["commit"]], text=True)
        self.assertIn("Approved design", shown)
        self.assertIn("Choose local storage", shown)
        self.assertNotIn("PRIVATE TRANSCRIPT", shown)
        self.assertNotIn("bearer_secret", shown)
        decisions = json.loads((self.repo / "runs" / run["id"] / "decisions.json").read_text())
        self.assertEqual(decisions[0]["rationale"], "It is durable")

    def test_unapproved_spec_is_labeled_draft(self):
        run = self.store.create_run("Build", "lead", [])
        self.store.set_phase(run["id"], "lead", "specification", "Not approved yet")
        result = export_run_history(self.store, run["id"], self.repo, self.git)
        spec = subprocess.check_output([self.git, "-C", str(self.repo), "show",
                                        result["commit"] + ":runs/{}/specification.md".format(run["id"])], text=True)
        self.assertIn("# Draft specification", spec)
        self.assertNotIn("# Approved specification", spec)

    def test_unchanged_export_returns_same_sha_without_duplicate_commit(self):
        run = self.store.create_run("Build", "lead", [])
        first = export_run_history(self.store, run["id"], self.repo, self.git)
        second = export_run_history(self.store, run["id"], self.repo, self.git)
        self.assertTrue(first["changed"])
        self.assertFalse(second["changed"])
        self.assertEqual(first["commit"], second["commit"])
        count = subprocess.check_output([self.git, "-C", str(self.repo), "rev-list", "--count", "HEAD"], text=True)
        self.assertEqual(count.strip(), "1")

    def test_git_failure_is_visible_and_does_not_delete_database_history(self):
        run = self.store.create_run("Keep this run", "lead", [])
        with self.assertRaisesRegex(TeamHistoryError, "git_path"):
            export_run_history(self.store, run["id"], self.repo, "/missing/trusted-git")
        self.assertEqual(self.store.get_run(run["id"])["objective"], "Keep this run")
        self.assertFalse(self.repo.exists())

    def test_refuses_to_commit_pre_staged_files_from_another_run(self):
        run = self.store.create_run("Build", "lead", [])
        export_run_history(self.store, run["id"], self.repo, self.git)
        outside = self.repo / "unrelated.txt"
        outside.write_text("keep separate")
        subprocess.check_call([self.git, "-C", str(self.repo), "add", "unrelated.txt"])
        with self.assertRaisesRegex(TeamHistoryError, "outside this export"):
            export_run_history(self.store, run["id"], self.repo, self.git)
        self.assertFalse(subprocess.check_output([self.git, "-C", str(self.repo), "status", "--porcelain"], text=True) == "")

    def test_refuses_a_hand_staged_file_inside_the_run_prefix(self):
        run = self.store.create_run("Build", "lead", [])
        export_run_history(self.store, run["id"], self.repo, self.git)
        manual = self.repo / "runs" / run["id"] / "manual.md"
        manual.write_text("not generated")
        subprocess.check_call([self.git, "-C", str(self.repo), "add",
                               str(manual.relative_to(self.repo))])
        with self.assertRaisesRegex(TeamHistoryError, "outside this export"):
            export_run_history(self.store, run["id"], self.repo, self.git)

    def test_repository_path_is_validated_before_touching_the_filesystem(self):
        run = self.store.create_run("Build", "lead", [])
        for bad in ("", "relative/history"):
            with self.assertRaises(TeamHistoryError):
                export_run_history(self.store, run["id"], bad, self.git)
        link = self.root / "history-link"
        link.symlink_to(self.root / "elsewhere")
        with self.assertRaisesRegex(TeamHistoryError, "must not be a symlink"):
            export_run_history(self.store, run["id"], link, self.git)
        self.assertFalse((self.root / "elsewhere").exists())

    def test_symlinked_run_directory_is_refused_before_creating_its_target(self):
        run = self.store.create_run("Build", "lead", [])
        export_run_history(self.store, run["id"], self.repo, self.git)
        run_dir = self.repo / "runs" / run["id"]
        shutil.rmtree(run_dir)
        planted = self.root / "planted"
        run_dir.symlink_to(planted)
        with self.assertRaisesRegex(TeamHistoryError, "symlink"):
            export_run_history(self.store, run["id"], self.repo, self.git)
        self.assertFalse(planted.exists())

    def test_remote_is_refused_before_permissions_change(self):
        run = self.store.create_run("Build", "lead", [])
        self.repo.mkdir()
        subprocess.check_call([self.git, "-C", str(self.repo), "init", "--quiet"])
        subprocess.check_call([self.git, "-C", str(self.repo), "remote", "add", "origin",
                               "https://example.invalid/history.git"])
        os.chmod(self.repo, 0o755)
        before = os.stat(self.repo).st_mode & 0o777
        with self.assertRaisesRegex(TeamHistoryError, "remotes"):
            export_run_history(self.store, run["id"], self.repo, self.git)
        self.assertEqual(os.stat(self.repo).st_mode & 0o777, before)

    def test_commit_does_not_run_repository_hooks(self):
        run = self.store.create_run("Build", "lead", [])
        export_run_history(self.store, run["id"], self.repo, self.git)
        hooks = self.repo / ".git" / "hooks"
        marker = self.root / "hook-ran"
        hook = hooks / "pre-commit"
        hook.write_text("#!/bin/sh\ntouch {}\n".format(marker))
        hook.chmod(0o700)
        self.store.set_phase(run["id"], "lead", "prototype")
        export_run_history(self.store, run["id"], self.repo, self.git)
        self.assertFalse(marker.exists())


if __name__ == "__main__":
    unittest.main()
