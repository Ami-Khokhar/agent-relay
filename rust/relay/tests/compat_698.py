#!/usr/bin/env python3
"""The worktrees, history exports and deliveries that the Python service left keep working."""
import hashlib
import shutil
import sqlite3
import subprocess
import unittest
from pathlib import Path

import python_state
from helper import Teams, copy_python_state, owned_worktree


class TeamCompatibility698(unittest.TestCase):
    def setUp(self):
        import service
        self.relay = service.ServiceTest("runTest")
        self.relay.setUp()
        self.addCleanup(self.relay.doCleanups)
        self.store = Teams(self.relay.relay)

    def git(self, folder, *args):
        return subprocess.run(["git", "-C", str(folder), "-c", "user.name=Agent Relay", "-c", "user.email=agent-relay@localhost",
                               *args], check=True, capture_output=True, text=True).stdout.strip()

    def commit_all(self, folder, message):
        self.git(folder, "add", "-A")
        self.git(folder, "commit", "-qm", message)
        return self.git(folder, "rev-parse", "HEAD")

    def dispatched(self, objective):
        run = self.store.create_run(objective, [{"id": "codex", "agentId": "team-worker"}])["id"]
        assignment = self.store.assign(run, "codex", "edit")
        self.store.start_build(run)

        def dispatch():
            status, result = self.relay.request("POST", f"/v1/teams/{run}/dispatch", {
                "assignmentId": assignment, "sourceRepo": str(self.relay.source_repo), "baseCommit": self.relay.source_commit})
            self.assertIn(status, (200, 202), result)
            self.assertEqual(self.relay.relay.wait_task(result["attempt"]["task_id"])["status"], "completed")
        return run, assignment, owned_worktree(self.relay.relay.state, run, "codex"), dispatch

    def test_team_compat_698_worktree_can_be_reused_and_checkpointed_by_legacy(self):
        relay = self.relay
        relay.init_dispatch_repo()
        run, assignment, tree, dispatch = self.dispatched("Worktree of this relay")
        dispatch()
        self.assertEqual(self.git(tree, "rev-parse", "HEAD"), relay.source_commit)
        (tree / "compatibility-proof.txt").write_text("written through the owned worktree\n")
        commit = self.commit_all(tree, "checkpoint")
        status, answer = relay.request("POST", f"/v1/teams/{run}/checkpoint", {"assignmentId": assignment})
        self.assertEqual(status, 200, answer)
        point = answer["checkpoint"]
        self.assertEqual((point["commit"], point["changed"], point["unsafe"]), (commit, ["compatibility-proof.txt"], []))

        run, _, tree, dispatch = self.dispatched("Worktree of the Python service")
        branch = "relay/team/" + "/".join(hashlib.sha256(name.encode()).hexdigest()[:20] for name in (run, "codex"))
        tree.parent.mkdir(mode=0o700, parents=True)
        self.git(relay.source_repo, "worktree", "add", "--quiet", "-b", branch, str(tree), relay.source_commit)
        tree.chmod(0o700)
        made = tree.stat().st_ino
        dispatch()
        self.assertEqual(tree.stat().st_ino, made)
        self.assertEqual(self.git(tree, "rev-parse", "--abbrev-ref", "HEAD"), branch)
        self.assertEqual(self.git(tree, "rev-parse", "HEAD"), relay.source_commit)

    def test_team_compat_698_native_refuses_legacy_history_linked_worktree_safely(self):
        relay = self.relay
        seed = Path(relay.tmp.name) / "history-seed"
        history_repo = Path(relay.tmp.name) / "team-history"
        seed.mkdir()
        self.git(seed, "init", "--quiet")
        (seed / "seed.txt").write_text("seed\n")
        self.commit_all(seed, "seed")
        self.git(seed, "worktree", "add", "--quiet", "--detach", str(history_repo), "HEAD")
        self.assertTrue((history_repo / ".git").is_file())

        # A linked worktree shares refs with the seed checkout, so native history
        # export keeps its dedicated-repository guard and must not write here.
        run = self.store.create_run("Linked history repo", [{"id": "codex", "agentId": "echo"}])
        before = self.git(history_repo, "rev-parse", "HEAD")
        status, refused = relay.request("POST", "/v1/teams/" + run["id"] + "/history", {})
        self.assertEqual(status, 500, refused)
        self.assertEqual(refused["error"], "history_export_failed")
        self.assertEqual(self.git(history_repo, "rev-parse", "HEAD"), before)
        self.assertEqual(self.git(history_repo, "status", "--porcelain"), "")

    def test_team_compat_698_native_rejects_arbitrary_history_gitfile(self):
        relay = self.relay
        history_repo = Path(relay.tmp.name) / "team-history"
        history_repo.mkdir()
        marker = history_repo / ".git"
        marker.write_text("not a gitdir\n")
        run = self.store.create_run("Invalid git marker", [{"id": "codex", "agentId": "echo"}])
        status, refused = relay.request("POST", "/v1/teams/" + run["id"] + "/history", {})
        self.assertEqual(status, 500, refused)
        self.assertEqual(refused["error"], "history_export_failed")
        self.assertEqual(marker.read_text(), "not a gitdir\n")
        self.assertEqual(list(history_repo.iterdir()), [marker])

    def open_python_state(self):
        old = Path(self.relay.tmp.name) / "python"
        copy_python_state(old)
        self.relay.stop()
        for name in ("teams.sqlite3", "executions.sqlite3"):
            shutil.copy2(old / "relay" / name, self.relay.relay.state / name)
        self.relay.start()
        return old

    def test_team_compat_698_history_export_is_an_idempotent_legacy_round_trip(self):
        relay = self.relay
        old = self.open_python_state() / "team-history"
        history_repo = Path(relay.tmp.name) / "team-history"
        files = {path.relative_to(old): path.read_text() for path in old.rglob("*") if path.is_file()}
        paths = sorted(map(str, files))
        export = lambda: relay.request("POST", f"/v1/teams/{python_state.RUN}/history", {})

        status, native = export()
        self.assertEqual((status, native["changed"], native["paths"]), (200, True, paths), native)
        self.assertEqual({path: (history_repo / path).read_text() for path in files}, files)
        self.assertEqual(self.git(history_repo, "log", "--format=%an <%ae> %s"),
                         f"Agent Relay <agent-relay@localhost> Export team run {python_state.RUN}")
        self.assertNotIn("Message one", self.git(history_repo, "show", native["commit"]))

        shutil.rmtree(history_repo)
        shutil.copytree(old, history_repo)
        history_repo.chmod(0o700)
        self.git(history_repo, "init", "--quiet")
        exported_by_python = self.commit_all(history_repo, f"Export team run {python_state.RUN}")
        status, reused = export()
        self.assertEqual((status, reused["changed"], reused["commit"], reused["paths"]), (200, False, exported_by_python, paths), reused)

    def test_team_compat_698_artifact_anchors_replies_assignments_and_message_order_survive_restart(self):
        relay = self.relay
        anchor = {"selector": "#section-2 > p:nth-child(1)", "quote": "keep anchor intact", "x": 0.25, "y": 0.75}
        artifacts = relay.artifactd()
        artifacts.publish("<section id='section-2'><p>keep anchor intact</p></section>", "migrated-doc")
        comment = artifacts.add_comment("migrated-doc", "Check this paragraph", author="owner", anchor=anchor, to=["codex"])
        reply = artifacts.reply(comment["id"], "Verified after migration", "codex")

        store = self.store
        run_id = store.create_run("Migrated ordering", [{"id": "codex", "agentId": "echo"}, {"id": "claude", "agentId": "echo"}])["id"]
        first_assign = store.assign(run_id, "codex", "Draft spec")
        second_assign = store.assign(run_id, "claude", "Review spec", dependencies=[first_assign])
        m1 = store.post_message(run_id, "lead", "codex", "Message one")
        m2 = store.post_message(run_id, "codex", "lead", "Message two", threadId=m1)
        m3 = store.post_message(run_id, "lead", "codex", "Message three", threadId=m1)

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

        for _ in range(2):
            artifacts.stop()
            artifacts.start()
            loaded, = artifacts.ask("GET", "/v1/artifacts/migrated-doc/comments")["comments"]
            self.assertEqual((loaded["id"], loaded["anchor"]), (comment["id"], anchor))
            self.assertEqual([(item["id"], item["body"]) for item in loaded["replies"]],
                             [(reply["id"], "Verified after migration")])

    def test_team_compat_698_history_outcomes_deduplicate_retries_across_restart(self):
        relay = self.relay
        self.open_python_state()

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
        self.assertEqual(ids.count(python_state.ROOT_TASK), 1, hist)
        self.assertEqual(ids.count(task_id), 1, hist)
        by_id = {row["id"]: row for row in hist["tasks"]}
        self.assertEqual(by_id[python_state.ROOT_TASK]["status"], "completed")
        self.assertEqual(by_id[task_id]["status"], "completed")

        status, usage = relay.request("GET", "/v1/history/usage")
        self.assertEqual(status, 200, usage)
        self.assertEqual(usage["totals"]["taskCount"], 7, usage)
        self.assertEqual(usage["totals"]["byStatus"]["completed"], 5, usage)

        # Negative control: a distinct task with a new requestId adds a new history entry.
        second = relay.submit(text="distinct second task", requestId="compat-698-second-key")
        self.assertNotEqual(second["id"], task_id)
        self.assertEqual(relay.wait(second)["status"], "completed")
        status, usage_after = relay.request("GET", "/v1/history/usage")
        self.assertEqual(status, 200, usage_after)
        self.assertEqual(usage_after["totals"]["taskCount"], 8, usage_after)

    def test_team_compat_698_per_recipient_delivery_state_and_expired_lease_reclaim_across_restart(self):
        relay = self.relay
        artifacts = relay.artifactd()
        artifacts.publish("<p>shared review</p>", "shared-doc")
        shared_comment = artifacts.add_comment("shared-doc", "Shared feedback for both", author="owner", to=["codex", "claude"])

        store = self.store
        run = store.create_run("Recipient isolation", [{"id": "codex", "agentId": "echo"}, {"id": "claude", "agentId": "echo"}])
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
