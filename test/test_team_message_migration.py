import json
import os
import sqlite3
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))
from teams import TeamStore


class TeamMessageMigrationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = os.path.join(self.temp.name, "teams.db")

    def _legacy(self):
        db = sqlite3.connect(self.path)
        db.executescript("""
            CREATE TABLE runs(id TEXT PRIMARY KEY, objective TEXT NOT NULL, lead TEXT NOT NULL,
                phase TEXT NOT NULL, spec TEXT, approved INTEGER NOT NULL, closed INTEGER NOT NULL,
                limits TEXT NOT NULL, created REAL NOT NULL, updated REAL NOT NULL);
            CREATE TABLE participants(run_id TEXT NOT NULL, id TEXT NOT NULL, role TEXT NOT NULL,
                harness TEXT, model TEXT, PRIMARY KEY(run_id,id));
            CREATE TABLE assignments(id TEXT PRIMARY KEY, run_id TEXT NOT NULL, participant_id TEXT NOT NULL,
                text TEXT NOT NULL, dependencies TEXT NOT NULL, updated REAL NOT NULL);
            CREATE TABLE events(seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL,
                run_id TEXT NOT NULL, kind TEXT NOT NULL, actor TEXT NOT NULL, recipient TEXT,
                thread_id TEXT, assignment_id TEXT, body TEXT NOT NULL, created REAL NOT NULL);
            CREATE TABLE deliveries(event_id TEXT NOT NULL, recipient TEXT NOT NULL,
                acknowledged REAL, PRIMARY KEY(event_id,recipient));
            INSERT INTO runs VALUES('r1','goal','lead','exploration',NULL,0,0,'{}',1,4);
            INSERT INTO participants VALUES('r1','lead','lead',NULL,NULL);
            INSERT INTO participants VALUES('r1','worker','worker',NULL,NULL);
            INSERT INTO assignments VALUES('a1','r1','worker','do it','[]',2);
            INSERT INTO events(seq,id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created)
                VALUES(3,'e1','r1','request','lead','worker',NULL,'a1','please review',3);
            INSERT INTO events(seq,id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created)
                VALUES(5,'e2','r1','advice','worker','lead','e1',NULL,'looks fine',5);
            INSERT INTO events(seq,id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created)
                VALUES(6,'e3','r1','summary','lead',NULL,NULL,NULL,'done',6);
            INSERT INTO deliveries VALUES('e1','worker',7.5);
            INSERT INTO deliveries VALUES('e2','lead',NULL);
        """)
        db.commit()
        db.close()
        return {"e1": 3.0, "e2": 5.0, "e3": 6.0}

    def test_old_events_and_deliveries_survive_in_the_shared_store(self):
        created = self._legacy()
        store = TeamStore(self.path)
        run = store.get_run("r1")
        events = {event["id"]: event for event in run["events"]}
        self.assertEqual(list(events), ["e1", "e2", "e3"])
        self.assertEqual(events["e1"]["run_id"], "r1")
        self.assertEqual(events["e1"]["actor"], "lead")
        self.assertEqual(events["e1"]["recipient"], "worker")
        self.assertEqual(events["e1"]["thread_id"], "e1")
        self.assertEqual(events["e1"]["assignment_id"], "a1")
        self.assertEqual(events["e1"]["body"], "please review")
        self.assertEqual(events["e1"]["created"], created["e1"])
        self.assertEqual(events["e2"]["thread_id"], "e1")
        self.assertIsNone(events["e3"]["recipient"])
        self.assertEqual(store.list_inbox("r1", "worker")[0]["acknowledged"], 7.5)
        self.assertEqual(store.list_inbox("r1", "worker", unread_only=True), [])
        self.assertEqual([item["id"] for item in store.list_inbox("r1", "lead")], ["e2"])
        self.assertEqual([item["id"] for item in store.list_inbox("r1", "lead", unread_only=True)], ["e2"])

        db = sqlite3.connect(self.path)
        rows = {(row[0], row[1]): (row[2], row[3]) for row in db.execute(
            "SELECT message_id,recipient,state,acked_at FROM deliveries")}
        self.assertEqual(rows[("e1", "worker")], ("acked", 7.5))
        self.assertEqual(rows[("e2", "lead")], ("pending", None))
        self.assertEqual(db.execute("SELECT count(*) FROM messages").fetchone()[0], 3)
        self.assertEqual(db.execute("SELECT context_kind,context_id FROM messages WHERE id='e1'").fetchone(),
                         ("team", "r1"))
        self.assertEqual(db.execute("PRAGMA user_version").fetchone()[0], 8)
        self.assertEqual(db.execute("SELECT type FROM sqlite_master WHERE name='events'").fetchone()[0], "view")
        db.close()

        TeamStore(self.path)
        self.assertEqual(len(TeamStore(self.path).get_run("r1")["events"]), 3)

    def test_old_event_without_a_delivery_gets_a_pending_one(self):
        db = sqlite3.connect(self.path)
        db.executescript("""
            CREATE TABLE runs(id TEXT PRIMARY KEY, objective TEXT NOT NULL, lead TEXT NOT NULL,
                phase TEXT NOT NULL, spec TEXT, approved INTEGER NOT NULL, closed INTEGER NOT NULL,
                limits TEXT NOT NULL, created REAL NOT NULL, updated REAL NOT NULL);
            CREATE TABLE participants(run_id TEXT NOT NULL, id TEXT NOT NULL, role TEXT NOT NULL,
                harness TEXT, model TEXT, PRIMARY KEY(run_id,id));
            CREATE TABLE assignments(id TEXT PRIMARY KEY, run_id TEXT NOT NULL, participant_id TEXT NOT NULL,
                text TEXT NOT NULL, dependencies TEXT NOT NULL, updated REAL NOT NULL);
            CREATE TABLE events(seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL,
                run_id TEXT NOT NULL, kind TEXT NOT NULL, actor TEXT NOT NULL, recipient TEXT,
                thread_id TEXT, assignment_id TEXT, body TEXT NOT NULL, created REAL NOT NULL);
            INSERT INTO runs VALUES('r2','goal','lead','exploration',NULL,0,0,'{}',1,1);
            INSERT INTO participants VALUES('r2','lead','lead',NULL,NULL);
            INSERT INTO participants VALUES('r2','worker','worker',NULL,NULL);
            INSERT INTO events(seq,id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created)
                VALUES(9,'e9','r2','message','lead','worker',NULL,NULL,'hi',9);
        """)
        db.commit()
        db.close()
        store = TeamStore(self.path)
        self.assertEqual([item["id"] for item in store.list_inbox("r2", "worker")], ["e9"])
        self.assertEqual(store.list_inbox("r2", "worker")[0]["acknowledged"], None)
        db = sqlite3.connect(self.path)
        self.assertEqual(db.execute(
            "SELECT state FROM deliveries WHERE message_id='e9' AND recipient='worker'").fetchone()[0],
            "pending")
        db.close()


if __name__ == "__main__":
    unittest.main()
