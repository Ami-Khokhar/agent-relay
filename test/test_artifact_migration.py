"""Legacy artifact comments move into the shared message store once."""
from __future__ import annotations

import json
import os
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

SRC = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src")
if SRC not in sys.path:
    sys.path.insert(0, SRC)

import artifact_store  # noqa: E402


def legacy(comments):
    return {
        "slug": "demo",
        "title": "Demo",
        "created": "2026-01-01T00:00:00Z",
        "updated": "2026-01-01T00:00:00Z",
        "origin": {"handle": "@pi", "session": "s1", "cwd": None,
                   "at": "2026-01-01T00:00:00Z"},
        "sessions": [{"id": "s1", "handle": "@pi", "cwd": None, "role": "origin",
                      "attachedAt": "2026-01-01T00:00:00Z",
                      "lastSeen": "2026-01-01T00:00:00Z"}],
        "presence": {},
        "versions": [{"n": 1, "created": "2026-01-01T00:00:00Z", "bytes": 1,
                      "sha256": "x", "note": None, "by": "@pi", "session": "s1"}],
        "comments": comments,
    }


class ArtifactMigrationTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.patch = mock.patch.dict(os.environ, {"AGENT_ARTIFACTS_DIR": self.dir})
        self.patch.start()
        self.addCleanup(self.patch.stop)

    def write(self, comments):
        root = Path(self.dir) / "demo"
        (root / "versions").mkdir(parents=True)
        (root / "versions" / "1.html").write_text("x", encoding="utf-8")
        (root / "artifact.json").write_text(json.dumps(legacy(comments)), encoding="utf-8")

    def read(self):
        return json.loads((Path(self.dir) / "demo" / "artifact.json").read_text(encoding="utf-8"))

    def test_legacy_comments_import_with_ids_sequences_claims_and_replies(self):
        until = time.time() + 30
        self.write([
            {"id": "cBBB", "seq": 2, "version": 1, "author": "@owner", "body": "two",
             "anchor": None, "status": "resolved", "created": "2026-02-02T00:00:00Z",
             "to": ["@pi"], "claims": {}, "replies": []},
            {"id": "cAAA", "seq": 1, "version": 1, "author": "@owner", "body": "one",
             "anchor": {"selector": "#a", "quote": "q"},
             "status": "open", "created": "2026-02-01T00:00:00Z", "to": ["@codex"],
             "claims": {"@codex": {"session": "sx", "at": "2026-02-01T01:00:00Z",
                                   "until": until}},
             "replies": [{"id": "rAAA", "author": "@codex", "body": "reply",
                          "created": "2026-02-03T00:00:00Z"}]},
            {"id": "cCCC", "seq": 3, "version": 1, "author": "@owner", "body": "any",
             "anchor": None, "status": "open", "created": "2026-02-04T00:00:00Z",
             "to": [], "claims": {}, "replies": []},
        ])
        artifact = artifact_store.load("demo")
        self.assertTrue(artifact["commentsMigrated"])
        comments = artifact_store.list_comments("demo")
        self.assertEqual([item["id"] for item in comments], ["cAAA", "cBBB", "cCCC"])
        self.assertEqual([item["seq"] for item in comments], [1, 2, 3])
        self.assertEqual(comments[0]["created"], "2026-02-01T00:00:00Z")
        self.assertEqual(comments[0]["delivery"][0]["state"], "claimed")
        self.assertEqual(comments[0]["delivery"][0]["session"], "sx")
        self.assertEqual([reply["id"] for reply in comments[0]["replies"]], ["rAAA"])
        self.assertEqual(comments[1]["delivery"][0]["state"], "resolved")
        self.assertEqual(comments[2]["to"], [])

    def test_import_is_idempotent_and_does_not_duplicate_replies(self):
        self.write([{"id": "cAAA", "seq": 1, "version": 1, "author": "@owner",
                     "body": "one", "anchor": None, "status": "open",
                     "created": "2026-02-01T00:00:00Z", "to": ["@pi"],
                     "claims": {},
                     "replies": [{"id": "rAAA", "author": "@pi", "body": "ok",
                                  "created": "2026-02-02T00:00:00Z"}]}])
        for _ in range(3):
            artifact_store.load("demo")
        comments = artifact_store.list_comments("demo")
        self.assertEqual(len(comments), 1)
        self.assertEqual([reply["id"] for reply in comments[0]["replies"]], ["rAAA"])

    def test_new_comments_write_the_store_and_not_the_json_array(self):
        self.write([])
        comment = artifact_store.add_comment("demo", "fresh")
        self.assertTrue(comment["id"].startswith("c"))
        self.assertEqual(comment["seq"], 1)
        self.assertEqual(self.read()["comments"], [])
        self.assertEqual([item["id"] for item in artifact_store.list_comments("demo")],
                         [comment["id"]])

    def test_an_unaddressed_comment_is_claimed_by_the_first_reader(self):
        self.write([])
        data = self.read()
        data["origin"] = None
        data["sessions"] = []
        (Path(self.dir) / "demo" / "artifact.json").write_text(json.dumps(data),
                                                             encoding="utf-8")
        comment = artifact_store.add_comment("demo", "anyone")
        self.assertEqual(comment["to"], [])
        first = artifact_store.inbox("demo", "@codex", session="s-codex")
        self.assertEqual([item["id"] for item in first["comments"]], [comment["id"]])
        second = artifact_store.inbox("demo", "@pi", session="s-pi")
        self.assertEqual(second["comments"], [])


if __name__ == "__main__":
    unittest.main()
