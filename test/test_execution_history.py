import base64
import json
import os
from pathlib import Path
import sys
import sqlite3
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))
import execution_history
from execution_history import ExecutionHistory


class ExecutionHistoryTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = os.path.join(self.temp.name, "history.sqlite")
        self.history = ExecutionHistory(self.path)
        self.addCleanup(self.history.close)

    def task(self, ident="one", **changes):
        return {"id": ident, "agentId": "agent", "sessionId": "session", "depth": 0,
                "status": "queued", "createdAt": "2026-01-01T00:00:00Z",
                "input": "secret prompt", **changes}

    def test_transitions_replay_metrics_and_private_metadata(self):
        task = self.task(workflowId="flow", teamId="team", password="secret credential")
        self.history.record(task)
        self.history.record({**task, "status": "running", "startedAt": "2026-01-01T00:00:01Z"})
        finished = {**task, "status": "completed", "startedAt": "2026-01-01T00:00:01Z",
                    "finishedAt": "2026-01-01T00:00:03Z", "output": "private output",
                    "error": "private error", "_usage": {"inputTokens": 9, "outputTokens": 4}}
        self.history.record(finished)
        self.history.record(task)
        self.history.record(finished)
        result = self.history.tasks({})["tasks"]
        self.assertEqual(len(result), 1)
        self.assertEqual(result[0]["status"], "completed")
        self.assertEqual(result[0]["rootTaskId"], "one")
        self.assertEqual(result[0]["runtimeMs"], 2000)
        self.assertNotIn("secret", repr(result))
        self.assertNotIn("private", repr(result))
        totals = self.history.usage({})["totals"]
        self.assertEqual((totals["taskCount"], totals["inputTokens"], totals["outputTokens"]), (1, 9, 4))
        self.assertEqual(totals["inputTokensMissing"], 0)
        self.assertEqual(self.history.usage({})["byWorkflow"][0]["workflowId"], "flow")
        self.assertEqual(os.stat(self.path).st_mode & 0o777, 0o600)
        with open(self.path, "rb") as handle:
            data = handle.read()
        for secret in (b"secret prompt", b"secret credential", b"private output", b"private error"):
            self.assertNotIn(secret, data)

    def test_recover_once_and_reopen(self):
        self.history.record(self.task())
        self.history.record(self.task("two", status="running", startedAt="2026-01-01T00:00:01Z"))
        self.history.recover()
        original = self.history.tasks({})["tasks"]
        self.history.recover()
        self.history.record(self.task())
        other = ExecutionHistory(self.path)
        try:
            self.assertEqual(other.tasks({})["tasks"], original)
            self.assertTrue(all(row["status"] == "interrupted" for row in original))
            self.assertTrue(all(row["runtimeMs"] is None for row in original))
            self.assertEqual(other.usage({})["totals"]["inputTokensMissing"], 2)
        finally:
            other.close()

    def test_large_token_counts_are_bounded(self):
        self.history.record(self.task(status="completed", _usage={"inputTokens": 2**100}))
        self.assertEqual(self.history.tasks({})["tasks"][0]["inputTokens"], 2**63 - 1)

    def test_filters_and_stable_pagination(self):
        for ident in ("a", "b", "c"):
            self.history.record(self.task(ident, agentId="other" if ident == "a" else "agent"))
        first = self.history.tasks({"agentId": "agent", "limit": "1"})
        second = self.history.tasks({"agentId": "agent", "limit": "1", "cursor": first["nextCursor"]})
        self.assertEqual([first["tasks"][0]["id"], second["tasks"][0]["id"]], ["c", "b"])
        self.assertIsNone(second["nextCursor"])
        self.assertEqual(self.history.usage({"agentId": "other"})["totals"]["taskCount"], 1)
        for invalid in ({"limit": "0"}, {"limit": "501"}, {"cursor": "bad"}, {"status": "bogus"}, {"unknown": "x"}):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                self.history.tasks(invalid)


    def test_pagination_across_null_created_at_and_index_usage(self):
        self.history.record(self.task("t1", createdAt="2026-01-01T00:00:02Z"))
        self.history.record(self.task("t2", createdAt="2026-01-01T00:00:01Z"))
        self.history.record(self.task("t3", createdAt=None))
        self.history.record(self.task("t0", createdAt=None))
        seen = []
        cursor = None
        while True:
            page = self.history.tasks({"limit": "1", **({"cursor": cursor} if cursor else {})})
            seen.extend(row["id"] for row in page["tasks"])
            cursor = page["nextCursor"]
            if cursor is None:
                break
        self.assertEqual(seen, ["t1", "t2", "t3", "t0"])
        for cursor in (None, self.history.tasks({"limit": "1"})["nextCursor"], self.history.tasks({"limit": "3"})["nextCursor"]):
            with self.subTest(cursor=cursor):
                plan = self.page_plan({"limit": "50", **({"cursor": cursor} if cursor else {})})
                self.assertIn("tasks_created_order", plan)
                self.assertNotIn("TEMP B-TREE", plan)
                # A later page starts at its cursor instead of reading every newer row.
                self.assertEqual("SEARCH" in plan, cursor is not None)

    def page_plan(self, filters, history=None):
        """The query plan of the statement tasks() really runs."""
        history = history or self.history
        statements = []
        history._db.set_trace_callback(statements.append)
        try:
            history.tasks(filters)
        finally:
            history._db.set_trace_callback(None)
        (statement,) = statements
        return " ".join(row[3] for row in history._db.execute("EXPLAIN QUERY PLAN " + statement))

    def seed_mixed_timestamps(self):
        """Interleave the ids of missing, empty and equal timestamps. Return the rows in page order."""
        early, late = "2026-01-01T00:00:01Z", "2026-01-01T00:00:02Z"
        created = {"a": None, "b": "", "c": early, "d": None, "e": "", "f": late,
                   "g": early, "h": None, "i": "", "j": late, "k": early}
        for ident, value in created.items():
            self.history.record(self.task(ident, createdAt=value, agentId="even" if ident in "bdfhj" else "odd"))
        return [(ident, created[ident]) for ident in "jfkgcihedba"]

    def test_pages_hold_every_row_once_for_missing_empty_and_equal_timestamps(self):
        expected = self.seed_mixed_timestamps()
        for filters, idents in (({}, "abcdefghijk"), ({"agentId": "even"}, "bdfhj"), ({"agentId": "odd"}, "acegik")):
            reference = [row for row in expected if row[0] in idents]
            for limit in (1, 2, 500):
                with self.subTest(filters=filters, limit=limit):
                    seen, cursor = [], None
                    while True:
                        page = self.history.tasks({**filters, "limit": str(limit), **({"cursor": cursor} if cursor else {})})
                        seen.extend((row["id"], row["createdAt"]) for row in page["tasks"])
                        self.assertLessEqual(len(seen), len(reference))
                        cursor = page["nextCursor"]
                        if cursor is None:
                            break
                    self.assertEqual(seen, reference)

    def test_cursors_issued_before_the_index_change_continue_at_the_same_row(self):
        expected = self.seed_mixed_timestamps()
        for position, (ident, created) in enumerate(expected, 1):
            with self.subTest(after=ident):
                # Earlier releases issued this cursor and wrote a missing timestamp as an empty one.
                cursor = base64.urlsafe_b64encode(json.dumps([created or "", ident], separators=(",", ":")).encode()).decode()
                rest = self.history.tasks({"cursor": cursor})["tasks"]
                self.assertEqual([(row["id"], row["createdAt"]) for row in rest], expected[position:])



    def test_filtered_tasks_migrates_legacy_indexes_and_uses_composite_index(self):
        path = Path(self.temp.name) / "legacy.sqlite3"
        db = sqlite3.connect(path)
        db.execute(
            "CREATE TABLE tasks ("
            + ", ".join(
                '"%s" %s'
                % (f, "INTEGER" if f in {"depth", "runtimeMs", "inputChars", "outputChars", "inputTokens", "outputTokens"} else "TEXT")
                + (" PRIMARY KEY" if f == "id" else "")
                for f in execution_history._FIELDS
            )
            + ")"
        )
        db.execute('CREATE INDEX tasks_agentId ON tasks ("agentId")')
        db.execute("INSERT INTO tasks(id,agentId,status,createdAt) VALUES('t1','a1','completed','2026-01-01T00:00:01Z')")
        db.execute("INSERT INTO tasks(id,agentId,status,createdAt) VALUES('t2','a1','failed','2026-01-01T00:00:02Z')")
        db.execute("INSERT INTO tasks(id,agentId,status,createdAt) VALUES('t3','a2','failed','2026-01-01T00:00:03Z')")
        db.commit()
        before_plan = " ".join(
            row[3]
            for row in db.execute(
                'EXPLAIN QUERY PLAN SELECT id FROM tasks WHERE "agentId" = ? ORDER BY ' + execution_history._CREATED + ' DESC, id DESC LIMIT 51',
                ("a1",),
            )
        )
        self.assertIn("TEMP B-TREE", before_plan)
        db.close()

        migrated = execution_history.ExecutionHistory(path)
        try:
            page = migrated.tasks({"agentId": "a1", "limit": "10"})
            self.assertEqual([r["id"] for r in page["tasks"]], ["t2", "t1"])
            timestamp = migrated.tasks({"limit": "1"})["nextCursor"]
            missing = base64.urlsafe_b64encode(b'["","t1"]').decode()
            for field in ("rootTaskId", "sessionId", "agentId", "workflowId", "teamId", "status"):
                for cursor in (None, timestamp, missing):
                    with self.subTest(field=field, cursor=cursor):
                        plan = self.page_plan({field: "failed", **({"cursor": cursor} if cursor else {})}, migrated)
                        self.assertIn(f"tasks_{field}_created", plan)
                        self.assertNotIn("TEMP B-TREE", plan)
                        # A later page starts at its cursor inside the filter.
                        self.assertEqual("<expr><?" in plan, cursor is not None)
                legacy = migrated._db.execute(
                    "SELECT 1 FROM sqlite_master WHERE type='index' AND name=?",
                    (f"tasks_{field}",),
                ).fetchone()
                self.assertIsNone(legacy)
        finally:
            migrated.close()


if __name__ == "__main__":
    unittest.main()
