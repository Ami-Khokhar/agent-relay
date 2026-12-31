#!/usr/bin/env python3
"""Cross-runtime compatibility checks for team worktrees and history exports."""
import hashlib
import json
import os
import shutil
import socket
import sqlite3
import subprocess
import sys
import time
import unittest
import urllib.request
from pathlib import Path
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "src"))
import artifact_store
from execution_history import ExecutionHistory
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


    def _find_artifactd(self):
        candidates = [
            os.environ.get("RELAY_ARTIFACTD_BINARY"),
            str(ROOT / "rust" / "target" / "debug" / "artifactd"),
        ]
        target_dir = os.environ.get("CARGO_TARGET_DIR")
        if target_dir:
            candidates.insert(1, str(Path(target_dir) / "debug" / "artifactd"))
        for candidate in candidates:
            if candidate and os.access(candidate, os.X_OK):
                return candidate
        return None

    def _start_artifactd(self, binary, artifacts_dir):
        socks = []
        for _ in range(2):
            s = socket.socket()
            s.bind(("127.0.0.1", 0))
            socks.append(s)
        api_port, content_port = socks[0].getsockname()[1], socks[1].getsockname()[1]
        for s in socks:
            s.close()
        env = dict(
            os.environ,
            AGENT_ARTIFACTS_DIR=str(artifacts_dir),
            AGENT_ARTIFACTS_HOST="127.0.0.1",
            AGENT_ARTIFACTS_PORT=str(api_port),
            AGENT_ARTIFACTS_CONTENT_PORT=str(content_port),
        )
        proc = subprocess.Popen(
            [binary, "serve"],
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                err = proc.stderr.read() if proc.stderr else ""
                self.fail(f"artifactd exited early ({proc.returncode}): {err}")
            try:
                with opener.open(f"http://127.0.0.1:{api_port}/healthz", timeout=1) as resp:
                    if resp.status == 200:
                        return proc, api_port, opener
            except OSError:
                time.sleep(0.05)
        proc.kill()
        proc.wait(timeout=5)
        if proc.stderr:
            proc.stderr.close()
        self.fail("artifactd did not become healthy")

    def test_team_compat_698_artifact_anchors_replies_assignments_and_message_order_survive_restart(self):
        relay = self.relay
        artifacts_dir = Path(relay.tmp.name) / "artifacts"
        anchor = {"selector": "#section-2 > p:nth-child(1)", "quote": "keep anchor intact", "x": 0.25, "y": 0.75}
        with patch.object(artifact_store, "state_dir", return_value=artifacts_dir):
            artifact_store.publish("<section id='section-2'><p>keep anchor intact</p></section>", slug="migrated-doc")
            comment = artifact_store.add_comment(
                "migrated-doc", "Check this paragraph", author="owner", anchor=anchor, to=["codex"]
            )
            reply = artifact_store.reply(comment["id"], "Verified after migration", author="codex")

        store = TeamStore(Path(relay.tmp.name) / "teams.sqlite3")
        run = store.create_run("Migrated ordering", "lead", [{"id": "codex"}, {"id": "claude"}])
        run_id = run["id"]
        first_assign = store.assign(run_id, "lead", "codex", "Draft spec")
        second_assign = store.assign(run_id, "lead", "claude", "Review spec", dependencies=[first_assign])
        m1 = store.post_message(run_id, "lead", "codex", "Message one")
        m2 = store.post_message(run_id, "codex", "lead", "Message two", thread_id=m1)
        m3 = store.post_message(run_id, "lead", "codex", "Message three", thread_id=m1)

        # Restart native relay over the Python-seeded state.
        relay.stop()
        relay.start()

        status, team = relay.request("GET", "/v1/teams/" + run_id)
        self.assertEqual(status, 200, team)
        assignments = {item["id"]: item for item in team["team"]["assignments"]}
        self.assertEqual(set(assignments), {first_assign, second_assign})
        self.assertEqual(assignments[first_assign]["participant_id"], "codex")
        self.assertEqual(assignments[second_assign]["participant_id"], "claude")
        self.assertEqual(assignments[second_assign]["dependencies"], [first_assign])

        status, convo = relay.request("GET", "/v1/history/conversations?threadId=" + m1)
        self.assertEqual(status, 200, convo)
        self.assertEqual(
            [msg["body"] for msg in convo["messages"]],
            ["Message one", "Message two", "Message three"],
        )
        self.assertEqual(
            [msg["id"] for msg in convo["messages"]],
            [f"team:{run_id}:{mid}" for mid in (m1, m2, m3)],
        )

        status, art_convo = relay.request("GET", "/v1/history/conversations?threadId=" + comment["id"])
        self.assertEqual(status, 200, art_convo)
        self.assertEqual(
            [msg["body"] for msg in art_convo["messages"]],
            ["Check this paragraph", "Verified after migration"],
        )

        # If artifactd binary is present, verify comment anchors and replies survive an artifactd restart too.
        artifactd = self._find_artifactd()
        if artifactd:
            for _ in range(2):
                proc, api_port, opener = self._start_artifactd(artifactd, artifacts_dir)
                try:
                    with opener.open(f"http://127.0.0.1:{api_port}/v1/artifacts/migrated-doc/comments", timeout=3) as resp:
                        data = json.load(resp)
                    self.assertEqual(len(data["comments"]), 1, data)
                    loaded = data["comments"][0]
                    self.assertEqual(loaded["id"], comment["id"])
                    self.assertEqual(loaded["anchor"], anchor)
                    self.assertEqual(len(loaded["replies"]), 1)
                    self.assertEqual(loaded["replies"][0]["id"], reply["id"])
                    self.assertEqual(loaded["replies"][0]["body"], "Verified after migration")
                finally:
                    proc.terminate()
                    proc.wait(timeout=5)
                    if proc.stderr:
                        proc.stderr.close()

    def test_team_compat_698_history_outcomes_deduplicate_retries_across_restart(self):
        relay = self.relay
        relay.stop()

        history_db = Path(relay.tmp.name) / "executions.sqlite3"
        legacy = ExecutionHistory(history_db)
        try:
            legacy.record({
                "id": "legacy-task-1",
                "agentId": "echo",
                "status": "completed",
                "createdAt": "2026-12-30T10:00:00.000Z",
                "startedAt": "2026-12-30T10:00:01.000Z",
                "finishedAt": "2026-12-30T10:00:02.000Z",
                "input": "legacy input",
                "output": "legacy output",
            })
            # Replaying an earlier status for the same terminal task must not duplicate or regress it.
            legacy.record({
                "id": "legacy-task-1",
                "agentId": "echo",
                "status": "running",
                "createdAt": "2026-12-30T10:00:00.000Z",
            })
        finally:
            legacy.close()

        relay.start()

        first = relay.submit(text="idempotent retry proof", requestId="compat-698-retry-key")
        task_id = first["id"]
        # Retry with the same requestId before restart returns the same task without duplicating history.
        retried = relay.submit(text="idempotent retry proof", requestId="compat-698-retry-key")
        self.assertEqual(retried["id"], task_id)
        done = relay.wait(first)
        self.assertEqual(done["status"], "completed")

        relay.stop()
        relay.start()

        status, hist = relay.request("GET", "/v1/history/tasks")
        self.assertEqual(status, 200, hist)
        ids = [row["id"] for row in hist["tasks"]]
        self.assertEqual(ids.count("legacy-task-1"), 1, hist)
        self.assertEqual(ids.count(task_id), 1, hist)
        by_id = {row["id"]: row for row in hist["tasks"]}
        self.assertEqual(by_id["legacy-task-1"]["status"], "completed")
        self.assertEqual(by_id[task_id]["status"], "completed")

        status, usage = relay.request("GET", "/v1/history/usage")
        self.assertEqual(status, 200, usage)
        self.assertEqual(usage["totals"]["taskCount"], 2, usage)
        self.assertEqual(usage["totals"]["byStatus"]["completed"], 2, usage)

        # Negative control: a distinct task with a new requestId adds a new history entry.
        second = relay.submit(text="distinct second task", requestId="compat-698-second-key")
        self.assertNotEqual(second["id"], task_id)
        self.assertEqual(relay.wait(second)["status"], "completed")
        status, usage_after = relay.request("GET", "/v1/history/usage")
        self.assertEqual(status, 200, usage_after)
        self.assertEqual(usage_after["totals"]["taskCount"], 3, usage_after)

    def test_team_compat_698_per_recipient_delivery_state_and_expired_lease_reclaim_across_restart(self):
        relay = self.relay
        artifacts_dir = Path(relay.tmp.name) / "artifacts"
        with patch.object(artifact_store, "state_dir", return_value=artifacts_dir):
            artifact_store.publish("<p>shared review</p>", slug="shared-doc")
            shared_comment = artifact_store.add_comment(
                "shared-doc", "Shared feedback for both", author="owner", to=["codex", "claude"]
            )

        store = TeamStore(Path(relay.tmp.name) / "teams.sqlite3")
        run = store.create_run("Recipient isolation", "lead", [{"id": "codex"}, {"id": "claude"}])
        codex_msg = store.post_message(run["id"], "lead", "codex", "Codex task")
        claude_msg = store.post_message(run["id"], "lead", "claude", "Claude task")

        def call(action, body):
            return relay.request("POST", "/v1/inbox/" + action, body)

        # Codex claims both items, acknowledges the shared artifact comment, and leaves the team message claimed.
        status, codex_claimed = call("claim", {"recipient": "codex", "limit": 10})
        self.assertEqual(status, 200, codex_claimed)
        codex_by_id = {item["id"]: item for item in codex_claimed["items"]}
        self.assertEqual(set(codex_by_id), {shared_comment["id"], codex_msg})
        ack_body = {
            "recipient": "codex",
            **{k: codex_by_id[shared_comment["id"]][k] for k in ("surface", "sourceId", "id", "receipt")},
        }
        self.assertEqual(call("ack", ack_body)[0], 200)

        # Expire codex's lease on codex_msg directly in SQLite, then restart the native daemon.
        with sqlite3.connect(Path(relay.tmp.name) / "teams.sqlite3") as db:
            changed = db.execute(
                "UPDATE deliveries SET lease_until = 1.0 WHERE event_id = ? AND recipient = ?",
                (codex_msg, "codex"),
            ).rowcount
            self.assertEqual(changed, 1)

        relay.stop()
        relay.start()

        # Codex reclaims the expired team message with a fresh receipt; the acked comment is not replayed.
        status, reclaimed = call("claim", {"recipient": "codex", "limit": 10})
        self.assertEqual(status, 200, reclaimed)
        self.assertEqual([item["id"] for item in reclaimed["items"]], [codex_msg], reclaimed)
        self.assertNotEqual(reclaimed["items"][0]["receipt"], codex_by_id[codex_msg]["receipt"])
        # Negative control: stale receipt from before expiry is rejected with 409.
        stale_ack = {
            "recipient": "codex",
            **{k: codex_by_id[codex_msg][k] for k in ("surface", "sourceId", "id", "receipt")},
        }
        self.assertEqual(call("ack", stale_ack)[0], 409)
        fresh_ack = {
            "recipient": "codex",
            **{k: reclaimed["items"][0][k] for k in ("surface", "sourceId", "id", "receipt")},
        }
        self.assertEqual(call("ack", fresh_ack)[0], 200)

        # Claude's delivery state stayed completely independent across codex's ack, expiry, and restart.
        status, claude_claimed = call("claim", {"recipient": "claude", "limit": 10})
        self.assertEqual(status, 200, claude_claimed)
        self.assertEqual({item["id"] for item in claude_claimed["items"]}, {shared_comment["id"], claude_msg})

        # Second restart: codex has nothing replayed.
        relay.stop()
        relay.start()
        status, codex_after = call("claim", {"recipient": "codex", "limit": 10})
        self.assertEqual(status, 200, codex_after)
        self.assertEqual(codex_after["items"], [])

if __name__ == "__main__":
    unittest.main()
