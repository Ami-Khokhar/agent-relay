import json
import sqlite3

import os
import tempfile
import unittest
import sys
from unittest import mock
sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))
from teams import TeamError, TeamStore
import team_git


def team(path):
    store = TeamStore(path)
    run = store.create_run("Ship a useful change", "lead", [
        {"id": "worker-a", "role": "worker", "harness": "claude", "model": "m1", "agentId": "configured-a"},
        {"id": "worker-b", "role": "reviewer", "harness": "codex", "model": "m2"},
    ], {"max_concurrency": 2})
    return store, run["id"]


class TeamTests(unittest.TestCase):
 def setUp(self):
    self.temp = tempfile.TemporaryDirectory()
    self.addCleanup(self.temp.cleanup)
 def path(self):
    return os.path.join(self.temp.name, "teams.db")
 def test_run_and_ordered_records_survive_restart(self):
    path = self.path()
    store, rid = team(path)
    aid = store.assign(rid, "lead", "worker-a", "Implement the feature")
    first = store.post_message(rid, "worker-a", "worker-b", "Can you review this?", assignment_id=aid, kind="request")
    store.post_message(rid, "worker-b", "worker-a", "I will inspect it", thread_id=first)

    reopened = TeamStore(path)
    run = reopened.get_run(rid)
    assert run["limits"] == {"max_messages": 100, "max_concurrency": 2, "max_elapsed_seconds": 3600}
    assert [(p["id"], p["harness"], p["model"]) for p in run["participants"] if p["role"] != "lead"] == [
        ("worker-a", "claude", "m1"), ("worker-b", "codex", "m2")]
    self.assertEqual(next(p["agentId"] for p in run["participants"] if p["id"] == "worker-a"), "configured-a")
    assert run["assignments"][0]["id"] == aid
    assert [e["seq"] for e in run["events"]] == sorted(e["seq"] for e in run["events"])
    assert run["events"][-1]["thread_id"] == first
    assert reopened.list_runs()[0]["id"] == rid


 def test_worker_cannot_reassign_or_elevate_by_claiming_role(self):
    store, rid = team(self.path())
    with self.assertRaises(TeamError) as err:
        store.assign(rid, "worker-a", "worker-b", "Take over")
    assert (err.exception.status, err.exception.code) == (403, "lead_required")
    with self.assertRaises(TeamError) as err:
        store.assign(rid, "stranger", "worker-b", "Take over")
    assert err.exception.code == "not_participant"
    assert store.get_run(rid)["assignments"] == []
    store.assign(rid, "lead", "worker-a", "Implement")
    with self.assertRaises(TeamError) as err:
        store.post_message(rid, "worker-a", "worker-b", "Unrelated thread", thread_id="made-up")
    self.assertEqual(err.exception.code, "not_in_thread")

 def test_worker_thread_start_requires_own_existing_assignment(self):
    store, rid = team(self.path())
    store.assign(rid, "lead", "worker-a", "Implement")
    with self.assertRaises(TeamError) as err:
        store.post_message(rid, "worker-a", "worker-b", "Starting up")
    assert (err.exception.status, err.exception.code) == (403, "assignment_required")
    with self.assertRaises(TeamError) as err:
        store.post_message(rid, "worker-a", "worker-b", "Starting up", assignment_id="unknown")
    assert (err.exception.status, err.exception.code) == (404, "assignment_not_found")
    with self.assertRaises(TeamError) as err:
        store.post_message(rid, "worker-b", "worker-a", "Starting without an assignment")
    assert (err.exception.status, err.exception.code) == (403, "assignment_required")
    aid = store.get_run(rid)["assignments"][0]["id"]
    event = store.post_message(rid, "worker-a", "worker-b", "Starting up", assignment_id=aid)
    stored = next(e for e in store.get_run(rid)["events"] if e["id"] == event)
    assert stored["assignment_id"] == aid and stored["thread_id"] == event

 def test_reopen_is_lead_only_and_keeps_the_approval_gate(self):
    store, rid = team(self.path())
    store.set_phase(rid, "lead", "specification", "Acceptance: works", approved=True)
    store.close_run(rid, "lead", "Delivered")
    with self.assertRaises(TeamError) as err:
        store.reopen_run(rid, "worker-a", "build")
    assert err.exception.code == "lead_required"
    reopened = store.reopen_run(rid, "lead", "build", "Follow-up request")
    assert reopened["closed"] is False and reopened["phase"] == "build"
    assert reopened["events"][-1]["kind"] == "reopened"
    with self.assertRaises(TeamError) as err:
        store.reopen_run(rid, "lead", "build")
    assert err.exception.code == "run_open"
    other, other_id = team(self.path())
    other.close_run(other_id, "lead")
    with self.assertRaises(TeamError) as err:
        other.reopen_run(other_id, "lead", "build")
    assert err.exception.code == "spec_not_approved"


 def test_addressed_thread_conclusion_records_rationale(self):
    store, rid = team(self.path())
    aid = store.assign(rid, "lead", "worker-a", "Implement")
    root = store.post_message(rid, "worker-a", "worker-b", "Please review", assignment_id=aid)
    store.post_message(rid, "worker-b", "worker-a", "Looks good", thread_id=root, kind="advice")
    cid = store.conclude(rid, "worker-b", root, "Keep the implementation", "Review found no defect", "worker-a keeps ownership")
    conclusion = next(e for e in store.get_run(rid)["events"] if e["id"] == cid)
    assert conclusion["kind"] == "conclusion"
    assert json.loads(conclusion["body"]) == {
        "summary": "Keep the implementation", "rationale": "Review found no defect",
        "action": "worker-a keeps ownership", "needs_lead": False}
    self.assertNotIn(cid, [e["id"] for e in store.list_inbox(rid, "lead")])
    escalated = store.conclude(rid, "worker-b", root, "Need a scope decision", "Two valid alternatives",
                               needs_lead=True)
    self.assertIn(escalated, [e["id"] for e in store.list_inbox(rid, "lead", unread_only=True)])


 def test_build_requires_lead_approved_spec_and_close_stops_mutation(self):
    store, rid = team(self.path())
    with self.assertRaises(TeamError) as err:
        store.set_phase(rid, "lead", "build")
    assert err.exception.code == "spec_not_approved"
    with self.assertRaises(TeamError) as err:
        store.set_phase(rid, "worker-a", "specification", "spec", approved=True)
    assert err.exception.code == "lead_required"
    store.set_phase(rid, "lead", "specification", "Acceptance: works", approved=True)
    store.set_phase(rid, "lead", "build")
    assert store.get_run(rid)["phase"] == "build"
    store.set_phase(rid, "lead", "specification", "Revised acceptance", approved=False)
    assert store.get_run(rid)["approved"] is False
    with self.assertRaises(TeamError) as err:
        store.set_phase(rid, "lead", "build")
    self.assertEqual(err.exception.code, "spec_not_approved")
    store.set_phase(rid, "lead", "specification", "Revised acceptance", approved=True)
    store.close_run(rid, "lead", "Delivered")
    assert store.get_run(rid)["closed"] is True
    with self.assertRaises(TeamError) as err:
        store.post_message(rid, "worker-a", "worker-b", "More work")
    assert err.exception.code == "run_closed"
    with self.assertRaises(TeamError) as err:
        store.assign(rid, "lead", "worker-a", "Continue")
    assert err.exception.code == "run_closed"

 def test_limits_validation_and_expired_run_can_still_be_closed(self):
    with self.assertRaises(TeamError) as err:
        TeamStore(self.path()).create_run("goal", "lead", [{"id": []}], {})
    self.assertEqual(err.exception.code, "invalid_roster")
    with self.assertRaises(TeamError) as err:
        TeamStore(self.path()).create_run("goal", "lead", [], {"max_messages": float("inf")})
    self.assertEqual(err.exception.code, "invalid_limits")
    store = TeamStore(self.path())
    rid = store.create_run("goal", "lead", [], {"max_elapsed_seconds": 1})["id"]
    created = store.get_run(rid)["created"]
    with mock.patch("teams._now", return_value=created + 2):
        with self.assertRaises(TeamError) as err:
            store.set_phase(rid, "lead", "prototype")
    self.assertEqual(err.exception.code, "time_limit")
    store.close_run(rid, "lead", "Stopped after limit")
    self.assertTrue(store.get_run(rid)["closed"])

 def test_dependencies_must_exist_and_cannot_cycle(self):
    store, rid = team(self.path())
    with self.assertRaises(TeamError) as err:
        store.assign(rid, "lead", "worker-a", "A", ["missing"])
    self.assertEqual(err.exception.code, "invalid_dependencies")
    first = store.assign(rid, "lead", "worker-a", "A")
    second = store.assign(rid, "lead", "worker-b", "B", [first])
    with self.assertRaises(TeamError) as err:
        store.assign(rid, "lead", "worker-a", "A revised", [second])
    self.assertEqual(err.exception.code, "invalid_dependencies")

 def test_message_budget_is_enforced_and_assignment_count_is_not_execution_concurrency(self):
    store = TeamStore(self.path())
    rid = store.create_run("goal", "lead", [{"id": "a"}, {"id": "b"}],
                           {"max_messages": 1, "max_concurrency": 1})["id"]
    store.assign(rid, "lead", "a", "A")
    store.assign(rid, "lead", "b", "B")
    store.post_message(rid, "lead", "a", "One message")
    with self.assertRaises(TeamError) as err:
        store.post_message(rid, "lead", "b", "Over budget")
    self.assertEqual(err.exception.code, "message_limit")

 def test_recipient_delivery_ack_is_durable_and_does_not_create_an_answer(self):
    path = self.path()
    store, rid = team(path)
    event_id = store.post_message(rid, "lead", "worker-a", "Please inspect", kind="request")
    self.assertEqual([e["id"] for e in store.list_inbox(rid, "worker-a", unread_only=True)], [event_id])
    acknowledged = store.acknowledge_delivery(rid, "worker-a", event_id)
    reopened = TeamStore(path)
    self.assertEqual(reopened.list_inbox(rid, "worker-a", unread_only=True), [])
    self.assertEqual(reopened.list_inbox(rid, "worker-a")[0]["acknowledged"], acknowledged)
    self.assertEqual(len(reopened.get_run(rid)["events"]), 2)

 def test_main_view_exposes_lead_questions_only_until_answered(self):
    store, rid = team(self.path())
    aid = store.assign(rid, "lead", "worker-a", "Review API")
    store.set_lead_summary(rid, "lead", "Prototype is ready")
    store.post_message(rid, "worker-a", "lead", "Should we keep the API?", assignment_id=aid, kind="question")
    user_question = store.ask_user_question(rid, "lead", "Keep the current API shape?")
    artifact = store.add_artifact(rid, "lead", "prototype", "Preview", "file:///preview")
    view = store.main_view(rid)
    self.assertEqual(view["summary"]["text"], "Prototype is ready")
    self.assertEqual([q["body"] for q in view["questions"]], ["Keep the current API shape?"])
    self.assertTrue(view["questions"][0]["pending"])
    self.assertEqual(view["artifacts"][0]["id"], artifact["id"])
    self.assertIn("worker-a", view["inbox"])
    store.resolve_user_question(rid, "lead", user_question, "Keep it")
    self.assertEqual(store.main_view(rid)["questions"], [])

 def test_delivery_acknowledgment_cannot_cross_run_boundary(self):
    store, first = team(self.path())
    event_id = store.post_message(first, "lead", "worker-a", "For first run")
    second = store.create_run("other", "lead", [{"id": "worker-a"}])["id"]
    with self.assertRaises(TeamError) as err:
        store.acknowledge_delivery(second, "worker-a", event_id)
    self.assertEqual(err.exception.code, "delivery_not_found")

 def test_schema_upgrade_preserves_existing_run_and_assignment_records(self):
    path = self.path()
    db = sqlite3.connect(path)
    db.executescript("""
        CREATE TABLE runs(id TEXT PRIMARY KEY, objective TEXT NOT NULL, lead TEXT NOT NULL, phase TEXT NOT NULL,
            spec TEXT, approved INTEGER NOT NULL, closed INTEGER NOT NULL, limits TEXT NOT NULL, created REAL NOT NULL, updated REAL NOT NULL);
        CREATE TABLE participants(run_id TEXT NOT NULL, id TEXT NOT NULL, role TEXT NOT NULL, harness TEXT, model TEXT, PRIMARY KEY(run_id,id));
        CREATE TABLE assignments(id TEXT PRIMARY KEY, run_id TEXT NOT NULL, participant_id TEXT NOT NULL, text TEXT NOT NULL, dependencies TEXT NOT NULL, updated REAL NOT NULL);
        CREATE TABLE events(seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL, run_id TEXT NOT NULL,
            kind TEXT NOT NULL, actor TEXT NOT NULL, recipient TEXT, thread_id TEXT, assignment_id TEXT, body TEXT NOT NULL, created REAL NOT NULL);
        INSERT INTO runs VALUES('legacy-run','old goal','lead','exploration',NULL,0,0,'{"max_messages":8}',1,1);
        INSERT INTO participants VALUES('legacy-run','lead','lead',NULL,NULL);
        INSERT INTO participants VALUES('legacy-run','worker','worker',NULL,NULL);
        INSERT INTO assignments VALUES('legacy-assignment','legacy-run','worker','keep this','[]',2);
        INSERT INTO events(id,run_id,kind,actor,recipient,body,created) VALUES('legacy-event','legacy-run','request','lead','worker','still here',3);
    """)
    db.commit()
    db.close()
    store = TeamStore(path)
    run = store.get_run("legacy-run")
    self.assertEqual(run["assignments"][0]["text"], "keep this")
    self.assertEqual(run["assignments"][0]["revision"], 1)
    self.assertEqual(run["events"][0]["id"], "legacy-event")
    self.assertEqual(store.list_inbox("legacy-run", "worker")[0]["id"], "legacy-event")
    self.assertEqual(run["limits"], {"max_messages": 8, "max_concurrency": 4, "max_elapsed_seconds": 3600})

 def test_reopen_refreshes_the_elapsed_time_window(self):
    store = TeamStore(self.path())
    rid = store.create_run("goal", "lead", [{"id": "worker"}], {"max_elapsed_seconds": 10})["id"]
    created = store.get_run(rid)["created"]
    store.close_run(rid, "lead", "Delivered")
    with mock.patch("teams._now", return_value=created + 100):
        reopened = store.reopen_run(rid, "lead", "exploration")
    self.assertEqual(reopened["window_started"], created + 100)
    with mock.patch("teams._now", return_value=created + 105):
        store.assign(rid, "lead", "worker", "follow up")
    self.assertEqual(len(store.get_run(rid)["assignments"]), 1)

 def test_schema_upgrade_pins_legacy_dependency_revisions(self):
    path = self.path()
    db = sqlite3.connect(path)
    db.executescript("""
        CREATE TABLE runs(id TEXT PRIMARY KEY, objective TEXT NOT NULL, lead TEXT NOT NULL, phase TEXT NOT NULL,
            spec TEXT, approved INTEGER NOT NULL, closed INTEGER NOT NULL, limits TEXT NOT NULL, created REAL NOT NULL, updated REAL NOT NULL);
        CREATE TABLE assignments(id TEXT PRIMARY KEY, run_id TEXT NOT NULL, participant_id TEXT NOT NULL, text TEXT NOT NULL, dependencies TEXT NOT NULL, updated REAL NOT NULL);
        INSERT INTO runs VALUES('legacy-run','goal','lead','build',NULL,1,0,'{}',1,1);
        INSERT INTO assignments VALUES('dep','legacy-run','worker','prepare','[]',1);
        INSERT INTO assignments VALUES('use','legacy-run','worker','consume','["dep"]',2);
    """)
    db.commit()
    db.close()
    assignments = {a["id"]: a for a in TeamStore(path).get_run("legacy-run")["assignments"]}
    self.assertEqual(assignments["use"]["dependency_revisions"], {"dep": 1})

 def test_omitted_limits_receive_bounded_defaults(self):
    store = TeamStore(self.path())
    rid = store.create_run("goal", "lead", [{"id": "worker"}])["id"]
    self.assertEqual(store.get_run(rid)["limits"], TeamStore.DEFAULT_LIMITS)
    for index in range(100):
        store.post_message(rid, "lead", "worker", "Update {}".format(index))
    with self.assertRaises(TeamError) as err:
        store.post_message(rid, "lead", "worker", "Over limit")
    self.assertEqual(err.exception.code, "message_limit")

 def test_resume_bumps_the_revision_and_records_the_checkpoint(self):
    store, rid = team(self.path())
    store.set_phase(rid, "lead", "specification", "Acceptance: works", approved=True)
    store.set_phase(rid, "lead", "build")
    aid = store.assign(rid, "lead", "worker-a", "Implement the feature")
    attempt = store.prepare_attempt(rid, aid, "first", "prompt", assignment_revision=1,
                                    purpose="implementation")
    store.mark_interrupted(rid, attempt["id"], {"reason": "restart"})
    revision = store.resume_assignment(rid, aid, "a" * 40, attempt["id"])
    run = store.get_run(rid)
    self.assertEqual(revision, 2)
    self.assertEqual(run["assignments"][0]["revision"], 2)
    resumed = [event for event in run["events"] if event["kind"] == "resumed"]
    self.assertEqual(len(resumed), 1)
    body = json.loads(resumed[0]["body"])
    self.assertEqual((body["revision"], body["checkpoint"], body["priorAttemptId"]),
                     (2, "a" * 40, attempt["id"]))
    self.assertEqual(store.resumed_revision(rid, aid), 2)

 def test_resume_refuses_a_review_assignment_or_a_live_attempt(self):
    store, rid = team(self.path())
    store.set_phase(rid, "lead", "specification", "Acceptance: works", approved=True)
    store.set_phase(rid, "lead", "build")
    review = store.assign(rid, "lead", "worker-a", "Review it", purpose="review")
    with self.assertRaises(TeamError) as err:
        store.resume_assignment(rid, review, "a" * 40)
    self.assertEqual(err.exception.code, "resume_not_editing")
    aid = store.assign(rid, "lead", "worker-b", "Implement it")
    attempt = store.prepare_attempt(rid, aid, "live", "prompt", assignment_revision=1,
                                    purpose="implementation")
    with self.assertRaises(TeamError) as err:
        store.resume_assignment(rid, aid, "a" * 40, attempt["id"])
    self.assertEqual(err.exception.code, "resume_not_interrupted")

 def test_resume_limit_is_enforced_per_assignment(self):
    store = TeamStore(self.path())
    rid = store.create_run("goal", "lead", [{"id": "worker", "agentId": "a"}],
                           {"max_resumes": 1})["id"]
    store.set_phase(rid, "lead", "specification", "Acceptance", approved=True)
    store.set_phase(rid, "lead", "build")
    aid = store.assign(rid, "lead", "worker", "Implement")
    first = store.prepare_attempt(rid, aid, "one", "prompt", assignment_revision=1,
                                  purpose="implementation")
    store.mark_interrupted(rid, first["id"], {"reason": "restart"})
    store.resume_assignment(rid, aid, "a" * 40, first["id"])
    second = store.prepare_attempt(rid, aid, "two", "prompt", assignment_revision=2,
                                   purpose="implementation")
    store.mark_interrupted(rid, second["id"], {"reason": "restart"})
    with self.assertRaises(TeamError) as err:
        store.resume_assignment(rid, aid, "b" * 40, second["id"])
    self.assertEqual((err.exception.status, err.exception.code), (409, "resume_limit"))

 def test_abort_resume_discards_a_failed_untasked_attempt(self):
    store, rid = team(self.path())
    store.set_phase(rid, "lead", "specification", "Acceptance", approved=True)
    store.set_phase(rid, "lead", "build")
    aid = store.assign(rid, "lead", "worker-a", "Implement")
    first = store.prepare_attempt(rid, aid, "one", "prompt", assignment_revision=1,
                                  purpose="implementation")
    store.mark_interrupted(rid, first["id"], {"reason": "restart"})
    store.resume_assignment(rid, aid, "a" * 40, first["id"])
    second = store.prepare_attempt(rid, aid, "two", "prompt", assignment_revision=2,
                                   purpose="implementation")
    store.record_attempt_result(rid, second["id"], "failed", {"error": "command_input_too_large"})
    self.assertTrue(store.abort_resume(rid, aid, 2))
    view = store.get_run(rid)
    self.assertEqual(view["assignments"][0]["revision"], 1)
    self.assertFalse([event for event in view["events"] if event["kind"] == "resumed"])
    self.assertEqual([attempt["id"] for attempt in store.list_attempts(rid)], [first["id"]])
    self.assertFalse([event for event in view["events"] if event["kind"] == "attempt"
                      and second["id"] in event["body"]])

 def test_abort_resume_preserves_attempt_if_resume_event_is_invalid(self):
    store, rid = team(self.path())
    store.set_phase(rid, "lead", "specification", "Acceptance", approved=True)
    store.set_phase(rid, "lead", "build")
    aid = store.assign(rid, "lead", "worker-a", "Implement")
    first = store.prepare_attempt(rid, aid, "one", "prompt", assignment_revision=1,
                                  purpose="implementation")
    store.mark_interrupted(rid, first["id"], {"reason": "restart"})
    store.resume_assignment(rid, aid, "a" * 40, first["id"])
    second = store.prepare_attempt(rid, aid, "two", "prompt", assignment_revision=2,
                                   purpose="implementation")
    for body in ('[]', 'null', '{}'):
        with self.subTest(body=body):
            with store._db() as db:
                db.execute("UPDATE events SET body=? WHERE run_id=? AND kind='resumed'", (body, rid))
            before = store.get_run(rid)["events"]
            self.assertFalse(store.abort_resume(rid, aid, 2))
            self.assertEqual(store.get_run(rid)["events"], before)
            self.assertEqual([a["id"] for a in store.list_attempts(rid)], [first["id"], second["id"]])
    with store._db() as db:
        db.execute("DELETE FROM events WHERE run_id=? AND kind='resumed'", (rid,))
    self.assertFalse(store.abort_resume(rid, aid, 2))
    self.assertEqual([a["id"] for a in store.list_attempts(rid)], [first["id"], second["id"]])

 def test_state_lock_refuses_a_second_holder(self):
    path = os.path.join(self.temp.name, "teams.lock")
    fd = team_git.acquire(path, 0.5, "busy")
    try:
        with self.assertRaises(team_git.LockTimeout):
            team_git.acquire(path, 0.05, "busy")
    finally:
        team_git.release(fd)
    again = team_git.acquire(path, 0.5, "busy")
    team_git.release(again)

 def test_resume_blocked_is_recorded_once_per_attempt(self):
    store, rid = team(self.path())
    store.set_phase(rid, "lead", "specification", "Acceptance", approved=True)
    store.set_phase(rid, "lead", "build")
    aid = store.assign(rid, "lead", "worker-a", "Implement")
    attempt = store.prepare_attempt(rid, aid, "one", "prompt", assignment_revision=1,
                                    purpose="implementation")
    store.mark_interrupted(rid, attempt["id"], {"reason": "restart"})
    self.assertTrue(store.record_resume_blocked(rid, aid, attempt["id"], "checkpoint_missing"))
    self.assertFalse(store.record_resume_blocked(rid, aid, attempt["id"], "checkpoint_missing"))
    self.assertTrue(store.resume_blocked(rid, aid, attempt["id"]))
    events = [event for event in store.get_run(rid)["events"] if event["kind"] == "resume_blocked"]
    self.assertEqual(len(events), 1)
    self.assertEqual(json.loads(events[0]["body"])["reason"], "checkpoint_missing")

 def test_secondary_indexes_are_created_and_used_by_planner(self):
  with tempfile.TemporaryDirectory() as root:
   path = os.path.join(root, "teams.sqlite3")
   store, run = team(path)
   store.post_message(run, "lead", "worker-b", "hello")
   with sqlite3.connect(path) as db:
    names = {r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='index'")}
    for expected in ("events_run_seq", "events_conclusion_thread", "deliveries_recipient_pending", "assignments_run", "attempts_run", "artifacts_run"):
     self.assertIn(expected, names)
    plan = " ".join(r[3] for r in db.execute("EXPLAIN QUERY PLAN SELECT * FROM events WHERE run_id=? ORDER BY seq", (run,)))
    self.assertIn("events_run_seq", plan)
