import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))
from team_worktrees import WorktreeError, checkpoint_for, provision_edit_worktree


class TeamWorktreeTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.source = self.root / "source"
        self.source.mkdir()
        self.git = shutil.which("git")
        if not self.git:
            self.skipTest("git is required for local worktree integration tests")
        self.git_run(self.source, "init", "--quiet")
        (self.source / "shared.txt").write_text("base\n")
        self.git_run(self.source, "add", "shared.txt")
        self.git_run(self.source, "-c", "user.name=Test", "-c", "user.email=test@localhost",
                     "commit", "--quiet", "-m", "base")
        self.base = self.git_run(self.source, "rev-parse", "HEAD")
        self.state = self.root / "state"

    def tearDown(self):
        self.temp.cleanup()

    def git_run(self, cwd, *args):
        return subprocess.check_output([self.git, "-C", str(cwd), *args], text=True).strip()

    def commit(self, cwd, message):
        self.git_run(cwd, "-c", "user.name=Test", "-c", "user.email=test@localhost",
                     "commit", "--quiet", "-m", message)

    def provision(self, worker):
        return provision_edit_worktree(str(self.source), self.state, "run-1", worker,
                                       self.base, self.git)

    def test_two_editors_get_separate_branches_and_reuse_without_reset(self):
        # The source checkout has uncommitted work; provisioning must leave it alone.
        (self.source / "shared.txt").write_text("source local edit\n")
        alice = self.provision("alice")
        bob = self.provision("bob")
        self.assertNotEqual(alice["cwd"], bob["cwd"])
        self.assertNotEqual(alice["branch"], bob["branch"])
        self.assertEqual(Path(alice["cwd"], "shared.txt").read_text(), "base\n")
        Path(alice["cwd"], "shared.txt").write_text("alice edit\n")
        again = self.provision("alice")
        self.assertEqual(again, alice)
        self.assertEqual(Path(again["cwd"], "shared.txt").read_text(), "alice edit\n")
        self.assertEqual((self.source / "shared.txt").read_text(), "source local edit\n")
        self.assertEqual(self.git_run(alice["cwd"], "branch", "--show-current"), alice["branch"])
        self.assertEqual(alice["base_revision"], self.base)

    def test_existing_unowned_path_is_refused_and_preserved(self):
        run_key = hashlib.sha256(b"run-1").hexdigest()[:20]
        worker_key = hashlib.sha256(b"mallory").hexdigest()[:20]
        target = self.state / "worktrees" / run_key / worker_key
        target.mkdir(parents=True)
        marker = target / "keep.txt"
        marker.write_text("unowned data")
        with self.assertRaisesRegex(WorktreeError, "exists but is not a Git worktree"):
            self.provision("mallory")
        self.assertEqual(marker.read_text(), "unowned data")

    def test_non_repository_source_and_invalid_base_fail_explicitly(self):
        invalid = self.root / "not-a-repo"
        invalid.mkdir()
        with self.assertRaises(WorktreeError):
            provision_edit_worktree(str(invalid), self.state, "run", "worker", self.base, self.git)
        with self.assertRaisesRegex(WorktreeError, "full 40- or 64-character"):
            provision_edit_worktree(str(self.source), self.state, "run", "worker", "HEAD", self.git)
        self.assertEqual(self.git_run(self.source, "status", "--porcelain"), "")

    def test_state_inside_source_is_rejected_before_creating_files(self):
        state = self.source / ".agent-state"
        with self.assertRaisesRegex(WorktreeError, "outside the source checkout"):
            provision_edit_worktree(str(self.source), state, "run", "worker", self.base, self.git)
        self.assertFalse(state.exists())

    def test_existing_path_with_wrong_branch_is_rejected_without_moving_it(self):
        first = self.provision("worker")
        self.git_run(first["cwd"], "checkout", "--quiet", "-b", "someone-elses-branch")
        with self.assertRaisesRegex(WorktreeError, "unexpected branch"):
            self.provision("worker")
        self.assertEqual(self.git_run(first["cwd"], "rev-parse", "HEAD"), self.base)

    def test_state_path_that_is_a_file_is_refused(self):
        self.state.write_text("not a directory")
        with self.assertRaisesRegex(WorktreeError, "state_dir must be a usable directory"):
            self.provision("worker")

    def test_detached_owned_worktree_is_reported(self):
        first = self.provision("worker")
        self.git_run(first["cwd"], "checkout", "--quiet", "--detach", self.base)
        with self.assertRaisesRegex(WorktreeError, "detached HEAD"):
            self.provision("worker")

    def test_orphaned_branch_from_a_failed_provision_is_reused(self):
        run_key = hashlib.sha256(b"run-1").hexdigest()[:20]
        worker_key = hashlib.sha256(b"worker").hexdigest()[:20]
        branch = "relay/team/{}/{}".format(run_key, worker_key)
        self.git_run(self.source, "branch", branch, self.base)
        result = self.provision("worker")
        self.assertEqual(result["branch"], branch)
        self.assertEqual(self.git_run(result["cwd"], "rev-parse", "HEAD"), self.base)

    def test_chmod_failure_is_a_worktree_error(self):
        with mock.patch("team_worktrees.os.chmod", side_effect=OSError(1, "operation not permitted")):
            with self.assertRaisesRegex(WorktreeError, "real directory"):
                self.provision("worker")

    def test_worktree_creation_does_not_run_checkout_hooks(self):
        marker = self.root / "hook-ran"
        hook = self.source / ".git" / "hooks" / "post-checkout"
        hook.write_text("#!/bin/sh\ntouch {}\n".format(marker))
        hook.chmod(0o700)
        self.provision("worker")
        self.assertFalse(marker.exists())

    def test_a_deleted_owned_worktree_is_pruned_and_recreated(self):
        first = self.provision("worker")
        shutil.rmtree(first["cwd"])
        again = self.provision("worker")
        self.assertEqual(again["cwd"], first["cwd"])
        self.assertEqual(self.git_run(again["cwd"], "rev-parse", "HEAD"), self.base)

    def test_a_resume_revision_gets_its_own_worktree_and_branch(self):
        first = self.provision("worker")
        Path(first["cwd"], "shared.txt").write_text("checkpoint\n")
        self.git_run(first["cwd"], "add", "shared.txt")
        self.commit(first["cwd"], "checkpoint")
        tip = self.git_run(first["cwd"], "rev-parse", "HEAD")
        second = provision_edit_worktree(str(self.source), self.state, "run-1", "worker", tip,
                                         self.git, revision=2)
        self.assertNotEqual((second["cwd"], second["branch"]), (first["cwd"], first["branch"]))
        self.assertEqual(Path(second["cwd"], "shared.txt").read_text(), "checkpoint\n")
        self.assertEqual(self.git_run(second["cwd"], "rev-parse", "HEAD"), tip)
        self.assertEqual(second["base_revision"], tip)

    def test_checkpoint_for_uses_the_branch_when_the_worktree_is_gone(self):
        first = self.provision("worker")
        Path(first["cwd"], "shared.txt").write_text("checkpoint\n")
        self.git_run(first["cwd"], "add", "shared.txt")
        self.commit(first["cwd"], "checkpoint")
        tip = self.git_run(first["cwd"], "rev-parse", "HEAD")
        provenance = {"source_repo": str(self.source), "base_commit": self.base,
                      "branch": first["branch"], "worktree": first["cwd"]}
        shutil.rmtree(first["cwd"])
        point = checkpoint_for(provenance, self.git)
        self.assertEqual(point["commit"], tip)

    def test_checkpoint_for_returns_the_base_when_nothing_was_committed(self):
        first = self.provision("worker")
        provenance = {"source_repo": str(self.source), "base_commit": self.base,
                      "branch": first["branch"], "worktree": first["cwd"]}
        point = checkpoint_for(provenance, self.git)
        self.assertEqual(point["commit"], self.base)
        self.assertEqual(point["changed"], [])

    def test_checkpoint_for_reads_the_tip_and_names_secret_paths(self):
        first = self.provision("worker")
        Path(first["cwd"], "STATE.md").write_text("next: run tests\n")
        Path(first["cwd"], ".env").write_text("SECRET=1\n")
        Path(first["cwd"], ".env.example").write_text("SECRET=changeme\n")
        self.git_run(first["cwd"], "add", "STATE.md", ".env", ".env.example")
        self.commit(first["cwd"], "checkpoint")
        tip = self.git_run(first["cwd"], "rev-parse", "HEAD")
        provenance = {"source_repo": str(self.source), "base_commit": self.base,
                      "branch": first["branch"], "worktree": first["cwd"]}
        point = checkpoint_for(provenance, self.git)
        self.assertEqual(point["commit"], tip)
        self.assertIn("STATE.md", point["changed"])
        self.assertIn(".env.example", point["changed"])
        self.assertEqual(point["unsafe"], [".env"])

    def test_checkpoint_for_sees_a_secret_added_only_by_a_merge_commit(self):
        first = self.provision("worker")
        self.git_run(first["cwd"], "checkout", "--quiet", "-b", "side", self.base)
        Path(first["cwd"], "side.txt").write_text("side\n")
        self.git_run(first["cwd"], "add", "side.txt")
        self.commit(first["cwd"], "side")
        side = self.git_run(first["cwd"], "rev-parse", "HEAD")
        self.git_run(first["cwd"], "checkout", "--quiet", first["branch"])
        Path(first["cwd"], ".env").write_text("SECRET=1\n")
        self.git_run(first["cwd"], "add", ".env")
        tree = self.git_run(first["cwd"], "write-tree")
        merge = subprocess.check_output(
            [self.git, "-C", first["cwd"], "-c", "user.name=Test",
             "-c", "user.email=test@localhost", "commit-tree", tree,
             "-p", self.base, "-p", side],
            input="merge\n", text=True).strip()
        self.git_run(first["cwd"], "update-ref", "refs/heads/" + first["branch"], merge)
        provenance = {"source_repo": str(self.source), "base_commit": self.base,
                      "branch": first["branch"], "worktree": first["cwd"]}
        point = checkpoint_for(provenance, self.git)
        self.assertEqual(point["commit"], merge)
        self.assertIn(".env", point["unsafe"])

    def test_checkpoint_for_sees_a_secret_under_a_path_git_would_quote(self):
        first = self.provision("worker")
        for folder in ("caf\u00e9", 'a"b'):
            with self.subTest(folder=folder):
                Path(first["cwd"], folder).mkdir()
                Path(first["cwd"], folder, ".env").write_text("SECRET=1\n")
                self.git_run(first["cwd"], "add", folder)
                self.commit(first["cwd"], "checkpoint")
                point = checkpoint_for(
                    {"source_repo": str(self.source), "base_commit": self.base,
                     "branch": first["branch"], "worktree": first["cwd"]}, self.git)
                self.assertIn(folder + "/.env", point["unsafe"])

    def test_prune_keeps_an_unrelated_missing_worktree_when_the_owned_one_is_healthy(self):
        first = self.provision("worker")
        other = self.root / "other"
        self.git_run(self.source, "worktree", "add", "--quiet", str(other), self.base)
        shutil.rmtree(other)
        again = self.provision("worker")
        self.assertEqual(again, first)
        listing = self.git_run(self.source, "worktree", "list", "--porcelain")
        self.assertIn(str(other), listing)


if __name__ == "__main__":
    unittest.main()
