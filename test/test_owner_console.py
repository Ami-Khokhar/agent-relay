import contextlib
from http.client import HTTPConnection
import json
from pathlib import Path
import tempfile
import threading
import time
import unittest

from src import cloud_doorway as door
from src import doorway_poll as poll
from src import owner_console as console
from src.teams import TeamStore


class ConsoleTests(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        root = Path(self.folder.name)
        self.inbox, self.local, teams = (root / name for name in ("inbox", "local", "teams"))
        for part in (self.inbox, self.local, teams):
            part.mkdir(mode=0o700)
        names = self.inbox / "inbox-profiles.json"
        names.write_text('["toy","second"]')
        names.chmod(0o600)
        for part in (self.inbox, self.local):
            with contextlib.closing(door.connect(part / "lab.sqlite3")):
                (part / "lab.sqlite3").chmod(0o600)
        self.teams = teams / "teams.sqlite3"
        self.store = TeamStore(self.teams)
        self.team = self.store.create_run("private objective", "lead", [{"id":"worker","agentId":"worker"}], None)["id"]
        self.thread = self.store.post_message(self.team, "lead", "worker", "fictional private content")
        state = console.ConsoleState(self.inbox, self.local, self.teams)
        self.server = door.DoorwayServer(("127.0.0.1", 0), console.Console)
        self.server.state = state
        self.server.authority = f"127.0.0.1:{self.server.server_port}"
        self.origin = f"http://{self.server.authority}"
        thread = threading.Thread(target=self.server.serve_forever, args=(0.02,), daemon=True)
        thread.start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(thread.join, 3)
        self.addCleanup(self.server.shutdown)
        self.state = state
        self.headers = {}

    def call(self, method, path, body=None, extra=None, *, origin=True):
        conn = HTTPConnection("127.0.0.1", self.server.server_port, timeout=3)
        headers = {**self.headers, **(extra or {})}
        if origin:
            headers.setdefault("Origin", self.origin)
        if body is not None:
            headers.setdefault("Content-Type", "application/json")
        try:
            conn.request(method, console.API + path, body=door.encode(body) if body is not None else None, headers=headers)
            response = conn.getresponse()
            return response.status, json.loads(response.read()), dict(response.getheaders())
        finally:
            conn.close()

    def sign_in(self):
        code = self.state.bootstrap
        status, result, headers = self.call("POST", "/session", {"code": code})
        self.assertEqual(status, 200)
        for token in ("HttpOnly", "SameSite=Strict", "Max-Age=900"):
            self.assertIn(token, headers["Set-Cookie"])
        self.headers = {"Cookie": headers["Set-Cookie"].split(";")[0], "X-Console-CSRF": result["csrf"]}
        self.assertEqual(self.call("POST", "/session", {"code": code})[0], 401)

    def test_bootstrap_read_default_content_opt_in_no_team_writes(self):
        paths = [self.teams, self.inbox / "lab.sqlite3", self.local / "lab.sqlite3"]
        original = [p.read_bytes() for p in paths]
        self.assertEqual(self.call("GET", "/summary")[0], 401)
        self.assertEqual(self.call("POST", "/session", {"code": self.state.bootstrap}, origin=False)[0], 403)
        self.sign_in()
        status, projected, headers = self.call("GET", "/summary")
        self.assertEqual(status, 200)
        self.assertEqual(headers["Cache-Control"], "no-store")
        self.assertEqual(projected["teams"][0]["id"], self.team)
        self.assertEqual(projected["conversations"][0]["id"], self.thread)
        self.assertFalse(projected["capabilities"]["keysWrite"])
        self.assertFalse(projected["capabilities"]["jobDeny"])
        self.assertNotIn("private", str(projected))
        route = f"/conversations/{self.team}/{self.thread}"
        self.assertEqual(self.call("GET", route)[0], 403)
        self.state.show_text = True
        self.assertEqual(self.call("GET", route)[1]["messages"][0]["body"], "fictional private content")
        self.assertEqual(self.call("GET", "/summary", extra={"Origin": "https://outside.invalid"})[0], 403)
        self.assertEqual([p.read_bytes() for p in paths], original)
        missing = self.teams.parent / "absent" / "teams.sqlite3"
        self.assertFalse(console.team_metadata(missing)[0])
        self.assertFalse(missing.exists())

    def test_summary_shows_only_unanswered_user_questions(self):
        import sqlite3
        with sqlite3.connect(self.teams) as db:
            db.execute("INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?,?,?,?,?,?)",
                       ("q1", self.team, "user_question", "lead", "Choose a date", 1))
            db.execute("INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?,?,?,?,?,?)",
                       ("q2", self.team, "user_question", "lead", "Already answered", 2))
            db.executemany("INSERT INTO user_questions(event_id,answer_event_id) VALUES(?,?)",
                           [("q1", None), ("q2", "answer")])
        self.sign_in()
        status, body, _ = self.call("GET", "/summary")
        self.assertEqual(status, 200)
        self.assertEqual(body["questions"], [{"id": "q1", "teamId": self.team}])
        self.assertNotIn("Choose a date", str(body))
        self.state.show_text = True
        status, body, _ = self.call("GET", "/summary")
        self.assertEqual(status, 200)
        self.assertEqual(body["questions"], [{"id": "q1", "teamId": self.team, "question": "Choose a date"}])
        self.assertNotIn("fictional private content", str(body))

    def test_closing_a_team_takes_its_questions_off_the_waiting_list(self):
        self.store.ask_user_question(self.team, "lead", "Ship on Friday?")
        self.sign_in()
        self.assertEqual(len(self.call("GET", "/summary")[1]["questions"]), 1)
        self.store.close_run(self.team, "lead", "Done")
        self.assertEqual(self.call("GET", "/summary")[1]["questions"], [])

    def test_summary_exposes_read_only_trace_metadata(self):
        first = self.store.assign(self.team, "lead", "worker", "private assignment")
        self.sign_in()
        status, body, _ = self.call("GET", "/summary")
        self.assertEqual(status, 200)
        task = body["tasks"][0]
        self.assertEqual((task["id"], task["teamId"], task["participant"], task["status"]),
                         (first, self.team, "worker", "not_started"))
        self.assertEqual(task["dependencies"], [])
        self.assertIsInstance(task["updatedAt"], (int, float))
        self.assertNotIn("private assignment", str(body))

    def test_trace_projects_run_events_without_bodies_or_other_runs(self):
        assignment = self.store.assign(self.team, "lead", "worker", "private assignment")
        other = self.store.create_run("other objective", "lead", [{"id": "worker", "agentId": "worker"}], None)["id"]
        self.store.assign(other, "lead", "worker", "other private assignment")
        self.assertEqual(self.call("GET", f"/trace/{self.team}")[0], 401)
        self.sign_in()
        status, body, headers = self.call("GET", f"/trace/{self.team}")
        self.assertEqual(status, 200)
        self.assertEqual(headers["Cache-Control"], "no-store")
        self.assertEqual((body["runId"], body["source"], body["truncated"]), (self.team, "team", False))
        self.assertEqual(body["tasks"][0]["id"], assignment)
        self.assertEqual(body["tasks"][0]["participant"], "worker")
        kinds = [event["kind"] for event in body["events"]]
        self.assertIn("created", kinds)
        self.assertIn("assignment", kinds)
        self.assertIn("message", kinds)
        assigned = next(event for event in body["events"] if event["kind"] == "assignment")
        self.assertEqual((assigned["actor"], assigned["assignmentId"], assigned["recipient"]),
                         ("lead", assignment, "worker"))
        self.assertIsInstance(assigned["seq"], int)
        self.assertIsInstance(assigned["createdAt"], (int, float))
        self.assertEqual([event["seq"] for event in body["events"]],
                         sorted(event["seq"] for event in body["events"]))
        self.assertNotIn("private assignment", str(body))
        self.assertNotIn("fictional private content", str(body))
        self.assertTrue(all("body" not in event for event in body["events"]))
        self.assertNotIn("other private assignment", str(body))
        other_body = self.call("GET", f"/trace/{other}")[1]
        self.assertEqual(other_body["runId"], other)
        self.assertNotIn(assignment, str(other_body["events"]))
        self.assertEqual(self.call("GET", "/trace/missingrun")[0], 404)
        self.assertEqual(self.call("GET", "/trace/bad.id")[0], 404)

    def test_trace_after_seq_returns_only_newer_events_and_rejects_invalid_cursors(self):
        self.assertEqual(self.call("GET", f"/trace/{self.team}?after_seq=0")[0], 401)
        self.sign_in()
        status, initial, _ = self.call("GET", f"/trace/{self.team}")
        self.assertEqual(status, 200)
        cursor = initial["events"][-1]["seq"]
        status, empty, _ = self.call("GET", f"/trace/{self.team}?after_seq={cursor}")
        self.assertEqual(status, 200)
        self.assertEqual(empty["events"], [])
        self.assertFalse(empty["truncated"])
        other = self.store.create_run("other objective", "lead", [{"id": "worker", "agentId": "worker"}], None)["id"]
        self.store.assign(other, "lead", "worker", "other private assignment")
        added = self.store.assign(self.team, "lead", "worker", "second private assignment")
        self.store.ask_user_question(self.team, "lead", "Private follow-up question?")
        status, delta, headers = self.call("GET", f"/trace/{self.team}?after_seq={cursor}")
        self.assertEqual(status, 200)
        self.assertEqual(headers["Cache-Control"], "no-store")
        self.assertEqual([event["kind"] for event in delta["events"]], ["assignment", "user_question"])
        self.assertTrue(all(event["seq"] > cursor for event in delta["events"]))
        self.assertEqual(delta["events"][0]["assignmentId"], added)
        self.assertNotIn("second private assignment", str(delta))
        self.assertNotIn("Private follow-up question?", str(delta))
        self.assertNotIn("other private assignment", str(delta))
        for bad in ("", "after_seq=", "after_seq=-1", "after_seq=abc", "after_seq=1&after_seq=2", "foo=1"):
            code, err, _ = self.call("GET", f"/trace/{self.team}?{bad}")
            self.assertEqual((code, err), (400, {"error": "invalid_request"}), bad)
        self.assertEqual(self.call("GET", "/trace/missingrun?after_seq=0")[0], 404)

    def test_permission_expiry_replacement_and_one_time_reveal(self):
        self.sign_in()
        request = {"name": "demo", "profiles": ["toy"], "ttlSeconds": 300}
        self.assertEqual(self.call("POST", "/keys", request)[0], 403)
        self.state.keys_write = True
        self.assertEqual(self.call("POST", "/keys", request, {"X-Console-CSRF": "wrong"})[0], 403)
        status, created, _ = self.call("POST", "/keys", request)
        self.assertEqual(status, 200)
        self.assertEqual(self.call("POST", "/keys", request)[0], 409)
        self.assertNotIn(created["key"], str(self.call("GET", "/summary")))
        self.assertEqual(self.call("GET", "/session")[0], 200)
        with self.state.database(self.inbox, write=True) as db:
            pid = door.authenticate(db, "Bearer " + created["key"], int(time.time()))
            job = door.dispatch_tool(db, pid, {"toy": None}, "submit_job", {"profile":"toy","requestId":"pending"}, int(time.time()))
            expiry = created["expiresAt"]
            self.assertEqual(db.execute("SELECT expires FROM jobs WHERE id=?", (job["jobId"],)).fetchone()[0], expiry)
            with self.assertRaises(door.Refusal):
                door.authenticate(db, "Bearer " + created["key"], expiry)
            future_jobs = poll.pull(db, {"toy": None}, expiry)["jobs"]
            self.assertNotIn(job["jobId"], [j["jobId"] for j in future_jobs])
            db.execute("UPDATE key_expiry SET expires=? WHERE id=?", (int(time.time()), pid))
        self.assertFalse(self.call("GET", "/summary")[1]["keys"][0]["active"])
        cannot_expand = {"name":"demo","revision":created["revision"],"ttlSeconds":300,"profiles":["toy","second"]}
        self.assertEqual(self.call("POST", "/keys/replace", cannot_expand)[0], 400)
        status, replacement, _ = self.call("POST", "/keys/replace", {"name":"demo","revision":created["revision"],"ttlSeconds":300})
        self.assertEqual(status, 200)
        self.assertEqual(replacement["profiles"], ["toy"])
        self.assertNotEqual(created["key"], replacement["key"])
        with self.state.database(self.inbox, write=True) as db:
            pid = door.authenticate(db, "Bearer " + replacement["key"], int(time.time()))
            self.assertEqual(door.scoped(db,pid,{"toy":None,"second":None}), {"toy"})
        self.assertEqual(self.call("POST", "/keys/revoke", {"name":"demo","revision":created["revision"]})[0], 409)
        self.assertEqual(self.call("POST", "/keys/replace", {"name":"demo","revision":created["revision"],"ttlSeconds":300})[0], 409)
        self.assertEqual(self.call("GET", "/summary")[1]["keys"][0]["revision"], replacement["revision"])
        self.assertEqual(self.call("POST", "/keys/revoke", {"name":"demo","revision":replacement["revision"]})[0], 200)
        with self.state.database(self.inbox, write=True) as db:
            with self.assertRaises(door.Refusal):
                door.authenticate(db, "Bearer " + replacement["key"], int(time.time()))
        self.assertEqual(self.call("DELETE", "/session")[0], 200)
        self.assertEqual(self.call("GET", "/summary")[0], 401)

    def test_deny_requires_explicit_toggle_and_cannot_approve(self):
        self.sign_in()
        cfg = {"toy":{"agentId":"toy","cwd":"/tmp/toy","input":"fictional nowhere"}}
        with self.state.database(self.local, write=True) as db:
            key = door.issue(db,"toy",["toy"],cfg)
            now = int(time.time())
            pid = door.authenticate(db, "Bearer " + key, now)
            job = door.dispatch_tool(db,pid,cfg,"submit_job",{"profile":"toy","requestId":"deny"},now)["jobId"]
        self.assertEqual(self.call("POST","/jobs/deny",{"id":job})[0],403)
        self.state.job_deny = True
        self.assertEqual(self.call("POST","/jobs/approve",{"id":job})[0],404)
        self.assertEqual(self.call("POST","/jobs/deny",{"id":job})[0],200)
        self.assertEqual(self.call("GET","/summary")[1]["jobs"][0]["status"],"denied")

    def test_pending_local_job_stays_visible_after_newer_history(self):
        self.sign_in()
        now = int(time.time())
        with self.state.database(self.local, write=True) as db:
            def row(i, status, expires):
                return (f"job-{i}", "fixture-key", "toy", f"req-{i}",
                        "fictional-fingerprint", now + i, expires, status, None)
            rows = [row(0, "pending", now + 120), row(1, "pending", now - 1)]
            rows.extend(row(i, "completed", now + 120) for i in range(2, 107))
            db.executemany("INSERT INTO jobs VALUES(?,?,?,?,?,?,?,?,?)", rows)
        status, body, _ = self.call("GET", "/summary")
        self.assertEqual(status, 200)
        local = [job for job in body["jobs"] if job["source"] == "local"]
        self.assertEqual(len(local), 100)
        self.assertEqual((local[0]["id"], local[0]["status"]), ("job-0", "pending"))
        self.assertNotIn("job-1", [job["id"] for job in local])

    def test_live_key_stays_visible_after_expired_history(self):
        self.sign_in()
        now = int(time.time())
        with self.state.database(self.inbox, write=True) as db:
            for i in range(100):
                console.issue_console_key(db, f"expired-{i:03}", ["toy"], {"toy": None}, now - 1)
            console.issue_console_key(db, "zzz-live", ["toy"], {"toy": None}, now + 120)
        status, body, _ = self.call("GET", "/summary")
        self.assertEqual(status, 200)
        self.assertEqual(len(body["keys"]), 100)
        self.assertEqual((body["keys"][0]["name"], body["keys"][0]["active"]), ("zzz-live", True))

    def test_old_inbox_is_unavailable_without_read_side_migration(self):
        self.sign_in()
        with self.state.database(self.inbox, write=True) as db:
            db.execute("DROP TABLE key_expiry")
        file = self.inbox / "lab.sqlite3"
        before = file.read_bytes()
        self.assertEqual(self.call("GET", "/summary")[0], 503)
        self.assertEqual(file.read_bytes(), before)
        with self.state.database(self.inbox) as db:
            self.assertIsNone(db.execute("SELECT name FROM sqlite_master WHERE name='key_expiry'").fetchone())

    def test_decision_resolve_requires_opt_in_and_auth_and_is_idempotent(self):
        q1 = self.store.ask_user_question(self.team, "lead", "Ship on Friday?")
        closed_team = self.store.create_run("done", "lead", [{"id": "worker", "agentId": "worker"}], None)["id"]
        qclosed = self.store.ask_user_question(closed_team, "lead", "Closed question?")
        self.store.close_run(closed_team, "lead", "finished")
        self.sign_in()

        # Default read-only mode refuses decision resolution.
        status, summary, _ = self.call("GET", "/summary")
        self.assertEqual(status, 200)
        self.assertFalse(summary["capabilities"]["teamWrite"])
        self.assertEqual(summary["questions"], [{"id": q1, "teamId": self.team}])
        self.assertEqual(
            self.call("POST", "/decisions/resolve", {"teamId": self.team, "questionId": q1, "answer": "Ship Friday"})[:2],
            (403, {"error": "mutation_disabled"}),
        )

        # Enable team writes and verify negative auth controls first.
        self.state.team_write = True
        self.assertTrue(self.call("GET", "/summary")[1]["capabilities"]["teamWrite"])
        payload = {"teamId": self.team, "questionId": q1, "answer": "Ship Friday"}
        self.assertEqual(self.call("POST", "/decisions/resolve", payload, extra={"Cookie": "relay_console=wrong"})[0], 403)
        self.assertEqual(self.call("POST", "/decisions/resolve", payload, extra={"X-Console-CSRF": "wrong"})[0], 403)
        self.assertEqual(self.call("POST", "/decisions/resolve", payload, extra={"Origin": "http://127.0.0.1:9999"})[0], 403)

        # Invalid payloads, unknown IDs, and closed runs fail cleanly.
        self.assertEqual(self.call("POST", "/decisions/resolve", {**payload, "answer": "   "})[0], 400)
        self.assertEqual(self.call("POST", "/decisions/resolve", {**payload, "extra": 1})[0], 400)
        self.assertEqual(self.call("POST", "/decisions/resolve", {**payload, "teamId": "unknown"})[0], 404)
        self.assertEqual(self.call("POST", "/decisions/resolve", {**payload, "questionId": "unknown"})[0], 404)
        self.assertEqual(self.call("POST", "/decisions/resolve", {"teamId": closed_team, "questionId": qclosed, "answer": "Late"})[0], 409)

        # First resolution records a user_answer event visible in trace and TeamStore.
        status, first, _ = self.call("POST", "/decisions/resolve", {**payload, "answer": "  Ship Friday  "})
        self.assertEqual(status, 200, first)
        self.assertTrue(first["ok"])
        self.assertFalse(first["idempotent"])
        trace = self.call("GET", f"/trace/{self.team}")[1]
        answers = [e for e in trace["events"] if e["kind"] == "user_answer"]
        self.assertEqual(len(answers), 1)
        self.assertEqual((answers[0]["id"], answers[0]["threadId"], answers[0]["actor"]), (first["eventId"], q1, "lead"))
        delta = self.call("GET", f"/trace/{self.team}?after_seq={first['seq'] - 1}")[1]
        self.assertEqual([e["id"] for e in delta["events"]], [first["eventId"]])
        self.assertEqual(self.call("GET", "/summary")[1]["questions"], [])
        self.assertEqual(self.store.main_view(self.team)["questions"], [])

        # Identical retry is idempotent; conflicting duplicate resolution returns 409.
        status, retry, _ = self.call("POST", "/decisions/resolve", payload)
        self.assertEqual(status, 200, retry)
        self.assertTrue(retry["idempotent"])
        self.assertEqual((retry["eventId"], retry["seq"]), (first["eventId"], first["seq"]))
        self.assertEqual(len([e for e in self.call("GET", f"/trace/{self.team}")[1]["events"] if e["kind"] == "user_answer"]), 1)
        self.assertEqual(
            self.call("POST", "/decisions/resolve", {**payload, "answer": "Hold until Monday"})[:2],
            (409, {"error": "operation_not_available"}),
        )

    def test_console_project_summary_and_shared_thread_composer(self):
        import sqlite3
        with sqlite3.connect(self.teams) as db:
            db.executescript("CREATE TABLE projects(id TEXT PRIMARY KEY, owner TEXT, name TEXT, parent_id TEXT, created REAL, updated REAL); CREATE TABLE project_participants(project_id TEXT, participant_id TEXT, kind TEXT, created REAL, PRIMARY KEY(project_id, participant_id)); CREATE TABLE project_links(project_id TEXT, kind TEXT, ref_id TEXT, created REAL, PRIMARY KEY(project_id, kind, ref_id)); INSERT INTO projects VALUES('root','owner','Root',NULL,1,1),('shared-a','owner','Shared','root',2,2),('shared-b','owner','Shared','root',3,3); INSERT INTO project_participants VALUES('shared-a','worker','agent',2),('shared-b','worker','agent',3);")
            db.execute("INSERT INTO project_links VALUES('shared-a','team',?,2),('shared-b','team',?,3)", (self.team, self.team))
        self.sign_in(); self.state.team_write = True
        summary = self.call("GET", "/summary")[1]
        self.assertEqual([(p['id'], p['path'], p['teamIds'], p['participants']) for p in summary['projects']], [('root', 'Root', [], []), ('shared-a', 'Root / Shared', [self.team], ['worker']), ('shared-b', 'Root / Shared', [self.team], ['worker'])])
        self.assertEqual(self.call("POST", "/messages", {"teamId": self.team, "visibility": "team", "recipient": "worker", "body": "x"})[0], 400)
        status, shared, _ = self.call("POST", "/messages", {"teamId": self.team, "visibility": "team", "body": "Shared update"})
        self.assertEqual((status, shared['recipient'], shared['visibility'], shared['threadId']), (200, None, 'team', shared['eventId']))
        status, reply, _ = self.call("POST", "/messages", {"teamId": self.team, "visibility": "team", "threadId": shared['threadId'], "body": "Reply"})
        self.assertEqual((status, reply['threadId']), (200, shared['threadId']))
        self.assertEqual(self.call("POST", "/messages", {"teamId": self.team, "visibility": "team", "threadId": self.thread, "body": "No"})[0], 404)
        trace = self.call("GET", f"/trace/{self.team}")[1]
        self.assertEqual([e['visibility'] for e in trace['events'] if e['id'] in (shared['eventId'], reply['eventId'])], ['team', 'team'])
        summary = self.call("GET", "/summary")[1]
        self.assertEqual([t for t in summary['conversations'] if t['id'] == shared['threadId']], [{"id": shared['threadId'], "teamId": self.team, "status": "open", "visibility": "team"}])

    def test_console_message_composer_requires_opt_in_and_auth_and_delivers(self):
        closed_team = self.store.create_run("done", "lead", [{"id": "worker", "agentId": "worker"}], None)["id"]
        self.store.close_run(closed_team, "lead", "finished")
        self.sign_in()

        payload = {"teamId": self.team, "recipient": "worker", "body": "Please run tests"}
        # Read-only default refuses messages.
        self.assertEqual(self.call("POST", "/messages", payload)[:2], (403, {"error": "mutation_disabled"}))

        self.state.team_write = True
        # Negative auth controls.
        self.assertEqual(self.call("POST", "/messages", payload, extra={"Cookie": "relay_console=wrong"})[0], 403)
        self.assertEqual(self.call("POST", "/messages", payload, extra={"X-Console-CSRF": "wrong"})[0], 403)
        self.assertEqual(self.call("POST", "/messages", payload, extra={"Origin": "http://127.0.0.1:9999"})[0], 403)

        # Invalid payload, unknown team/recipient/thread, and closed run.
        self.assertEqual(self.call("POST", "/messages", {**payload, "body": "   "})[0], 400)
        self.assertEqual(self.call("POST", "/messages", {**payload, "extra": 1})[0], 400)
        self.assertEqual(self.call("POST", "/messages", {**payload, "teamId": "missing"})[0], 404)
        self.assertEqual(self.call("POST", "/messages", {**payload, "recipient": "ghost"})[0], 404)
        self.assertEqual(self.call("POST", "/messages", {**payload, "threadId": "missing"})[0], 404)
        self.assertEqual(self.call("POST", "/messages", {"teamId": closed_team, "recipient": "worker", "body": "late"})[0], 409)

        # Valid send records event + delivery visible in trace and worker inbox.
        status, sent, _ = self.call("POST", "/messages", payload)
        self.assertEqual(status, 200, sent)
        self.assertTrue(sent["ok"])
        self.assertEqual((sent["teamId"], sent["recipient"]), (self.team, "worker"))
        trace = self.call("GET", f"/trace/{self.team}")[1]
        self.assertIn("worker", trace["participants"])
        self.assertIn(sent["eventId"], [e["id"] for e in trace["events"]])
        inbox_ids = [item["id"] for item in self.store.list_inbox(self.team, "worker")]
        self.assertIn(sent["eventId"], inbox_ids)
