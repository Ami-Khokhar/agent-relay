import os
import hashlib
import json
import sys
import tempfile
import threading
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))
from team_execution import TeamExecutionError, TeamExecutor
from team_wake import TeamWake
from teams import TeamError, TeamStore


class TeamWakeTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = os.path.join(self.temp.name, "teams.db")
        self.store = TeamStore(self.path)
        self.run_id = self.store.create_run("goal", "lead", [
            {"id": "worker", "agentId": "configured-worker"}],
            {"max_concurrency": 2})["id"]
        self.store.set_phase(self.run_id, "lead", "specification", "criteria", approved=True)
        self.store.set_phase(self.run_id, "lead", "build")
        self.assignment_id = self.store.assign(self.run_id, "lead", "worker", "implement")
        self.children = []

    def executor(self, store=None):
        store = store or self.store

        def create_task(body):
            task_id = "task-{}".format(len(self.children) + 1)
            self.children.append(body)
            return 202, {"id": task_id, "status": "queued"}

        return TeamExecutor(store, create_task, lambda task_id: {"id": task_id, "status": "queued"})

    def record_prior_dispatch(self, source=True):
        after_seq = max((event["seq"] for event in self.store.get_run(self.run_id)["events"]), default=0)
        executor = self.executor()
        attempt = executor.dispatch(self.run_id, self.assignment_id, "initial")
        self.store.record_attempt_result(self.run_id, attempt["id"], "completed", {"ok": True})
        self.store.record_dispatch_provenance(
            self.run_id, self.assignment_id, 1,
            os.path.abspath(self.temp.name) if source else None,
            "a" * 40 if source else None, after_seq)
        return attempt

    def message(self, body="New detail"):
        return self.store.post_message(self.run_id, "lead", "worker", body, kind="question")

    def test_wake_is_durable_idempotent_and_ack_does_not_trigger_work(self):
        # This unread message was already included in the first prompt.
        old_event = self.message("Initial instructions")
        self.record_prior_dispatch()
        self.assertEqual(TeamStore(self.path).get_dispatch_provenance(
            self.run_id, self.assignment_id, 1)["base_commit"], "a" * 40)
        store = TeamStore(self.path)
        executor = self.executor(store)
        wake = TeamWake(store, lambda run, assignment, request, provenance:
                        executor.dispatch(run, assignment, request))
        self.assertEqual(wake.wake(self.run_id, "worker"), [])
        new_event = self.message("Please review this change")
        first = wake.wake(self.run_id, "worker")
        self.assertEqual(first[0]["status"], "dispatched")
        self.assertEqual(len(self.children), 2)
        self.assertNotEqual(first[0]["event_id"], old_event)
        replay = wake.wake(self.run_id, "worker")
        self.assertEqual(replay[0]["reason"], "already_processed")
        self.assertEqual(replay[0]["event_id"], new_event)
        self.assertEqual(len(self.children), 2)
        store.acknowledge_delivery(self.run_id, "worker", new_event)
        self.assertEqual(wake.wake(self.run_id, "worker"), [])
        self.assertEqual(len(self.children), 2)

    def test_wake_skips_participants_who_declare_no_communication(self):
        self.record_prior_dispatch()
        event = self.message()
        wake = TeamWake(self.store, lambda run, assignment, request, provenance:
                        self.executor().dispatch(run, assignment, request),
                        communication_for=lambda _agent_id: "none")
        outcomes = wake.wake(self.run_id, "worker")
        self.assertEqual(outcomes[0]["reason"], "communication_none")
        self.assertEqual(outcomes[0]["event_id"], event)
        self.assertEqual(len(self.children), 1)
        unread = {item["id"] for item in self.store.list_inbox(self.run_id, "worker", unread_only=True)}
        self.assertIn(event, unread)
        blocked = [item for item in self.store.get_run(self.run_id)["events"]
                   if item["kind"] == "wake_blocked"]
        self.assertEqual(len(blocked), 1)
        self.assertEqual(json.loads(blocked[0]["body"])["reason"], "communication_none")
        # A second reconciliation pass does not duplicate the blocked record.
        wake.wake(self.run_id, "worker")
        self.assertEqual(len([item for item in self.store.get_run(self.run_id)["events"]
                              if item["kind"] == "wake_blocked"]), 1)

    def test_wake_waits_until_existing_assignment_attempt_finishes(self):
        prior = self.executor().dispatch(self.run_id, self.assignment_id, "initial")
        self.store.record_dispatch_provenance(self.run_id, self.assignment_id, 1)
        event = self.message()
        wake = TeamWake(self.store, lambda run, assignment, request, provenance:
                        self.executor().dispatch(run, assignment, request))
        waiting = wake.wake(self.run_id, "worker")
        self.assertEqual(waiting[0]["reason"], "assignment_active")
        self.assertEqual(len(self.children), 1)
        self.store.record_attempt_result(self.run_id, prior["id"], "completed", {})
        self.assertEqual(wake.wake(self.run_id, "worker")[0]["event_id"], event)
        self.assertEqual(len(self.children), 2)

    def test_message_during_initial_submit_is_after_snapshot_and_wakes(self):
        after_seq = max((event["seq"] for event in self.store.get_run(self.run_id)["events"]), default=0)

        def create_task(body):
            self.children.append(body)
            self.message("Arrived while the first task was submitting")
            return 202, {"id": "initial-task", "status": "queued"}

        executor = TeamExecutor(self.store, create_task,
                                lambda task_id: {"id": task_id, "status": "queued"})
        initial = executor.dispatch(self.run_id, self.assignment_id, "initial")
        self.store.record_attempt_result(self.run_id, initial["id"], "completed", {})
        self.store.record_dispatch_provenance(self.run_id, self.assignment_id, 1, after_seq=after_seq)
        wake = TeamWake(self.store, lambda run, assignment, request, provenance:
                        self.executor().dispatch(run, assignment, request))
        self.assertEqual(wake.wake(self.run_id, "worker")[0]["status"], "dispatched")
        self.assertEqual(len(self.children), 2)

    def test_prepare_attempt_serializes_competing_revision_dispatches(self):
        barrier = threading.Barrier(2)
        successes, errors = [], []

        def prepare(request_id):
            barrier.wait()
            try:
                successes.append(self.store.prepare_attempt(
                    self.run_id, self.assignment_id, request_id, "prompt", 1,
                    expected_spec_hash=hashlib.sha256(b"criteria").hexdigest()))
            except TeamError as exc:
                errors.append(exc.code)

        threads = [threading.Thread(target=prepare, args=(f"race-{i}",)) for i in range(2)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(timeout=10)
        self.assertTrue(all(not thread.is_alive() for thread in threads))
        self.assertEqual(len(successes), 1)
        self.assertEqual(errors, ["assignment_active"])

    def test_expected_rejection_does_not_starve_later_participants(self):
        run = self.store.create_run("goal", "lead", [
            {"id": "a", "agentId": "configured-a"}, {"id": "b", "agentId": "configured-b"}],
            {"max_concurrency": 2})["id"]
        self.store.set_phase(run, "lead", "specification", "criteria", approved=True)
        self.store.set_phase(run, "lead", "build")
        assignments = {p: self.store.assign(run, "lead", p, "work") for p in ("a", "b")}
        executor = self.executor()
        for participant in ("a", "b"):
            attempt = executor.dispatch(run, assignments[participant], "initial-" + participant)
            self.store.record_attempt_result(run, attempt["id"], "completed", {})
        after_seq = max(event["seq"] for event in self.store.get_run(run)["events"])
        for participant in ("a", "b"):
            self.store.record_dispatch_provenance(run, assignments[participant], 1, after_seq=after_seq)
        for participant in ("a", "b"):
            self.store.post_message(run, "lead", participant, "follow-up", kind="question")

        def dispatch(run_id, assignment_id, request_id, provenance):
            if assignment_id == assignments["a"]:
                raise TeamExecutionError(409, "phase_gate", "blocked")
            return executor.dispatch(run_id, assignment_id, request_id)

        results = TeamWake(self.store, dispatch).wake(run)
        self.assertEqual([(item["assignment_id"], item["status"], item["reason"]) for item in results],
                         [(assignments["a"], "skipped", "phase_gate"),
                          (assignments["b"], "dispatched", None)])
        self.assertEqual(len(self.children), 3)

    def test_unavailable_worker_leaves_review_question_unanswered(self):
        run = self.store.create_run("review change", "lead", [
            {"id": "builder", "agentId": "builder"},
            {"id": "reviewer", "agentId": "reviewer"}],
            {"max_concurrency": 2})["id"]
        self.store.set_phase(run, "lead", "specification", "criteria", approved=True)
        self.store.set_phase(run, "lead", "build")
        builder = self.store.assign(run, "lead", "builder", "implement")
        reviewer = self.store.assign(run, "lead", "reviewer", "review")
        executor = self.executor()
        initial = executor.dispatch(run, builder, "builder-initial")
        self.store.record_attempt_result(run, initial["id"], "completed", {})
        self.store.record_dispatch_provenance(run, builder, 1)
        review = executor.dispatch(run, reviewer, "review-initial")
        self.store.record_attempt_result(run, review["id"], "completed", {"verdict": "blocked"})
        question = self.store.post_message(run, "reviewer", "builder", "What is the retry limit?",
                                           assignment_id=reviewer, kind="question")

        def unavailable(*_args):
            raise TeamExecutionError(409, "agent_not_configured", "Builder unavailable")

        outcomes = TeamWake(self.store, unavailable).wake(run, "builder")
        self.assertEqual([(item["status"], item["reason"]) for item in outcomes],
                         [("skipped", "agent_not_configured")])
        reopened = TeamStore(self.path)
        inbox = reopened.list_inbox(run, "builder", unread_only=True)
        pending = next(item for item in inbox if item["id"] == question)
        self.assertEqual((pending["kind"], pending["actor"], pending["recipient"]),
                         ("question", "reviewer", "builder"))
        thread = [event for event in reopened.get_run(run)["events"]
                  if event["thread_id"] == question]
        self.assertEqual([event["id"] for event in thread], [question])
        attempts = reopened.list_attempts(run)
        self.assertEqual({item["id"] for item in attempts}, {initial["id"], review["id"]})
        self.assertEqual(next(item for item in attempts if item["id"] == review["id"])["result"],
                         {"verdict": "blocked"})

    def test_owner_token_refusal_is_skipped_without_error_logging(self):
        self.record_prior_dispatch()
        self.message()

        def refuse(*_args):
            raise TeamExecutionError(409, "team_owner_token_exposed", "blocked")

        with mock.patch("team_wake.logging.exception") as log:
            results = TeamWake(self.store, refuse).wake(self.run_id, "worker")
        self.assertEqual((results[0]["status"], results[0]["reason"]),
                         ("skipped", "team_owner_token_exposed"))
        log.assert_not_called()

    def test_unexpected_wake_exception_is_logged_and_reported_failed(self):
        self.record_prior_dispatch()
        self.message()

        def broken(*_args):
            raise RuntimeError("bug")

        with self.assertLogs(level="ERROR") as logs:
            results = TeamWake(self.store, broken).wake(self.run_id, "worker")
        self.assertEqual(results[0]["status"], "failed")
        self.assertEqual(results[0]["reason"], "dispatch_failed")
        self.assertIn("unexpected team wake failure", "\n".join(logs.output))

    def test_none_communication_rejection_is_skipped_not_reported_failed(self):
        self.record_prior_dispatch()
        self.message()

        def create_task(_body):
            self.fail("a participant that declares communication none must not be dispatched")

        executor = TeamExecutor(self.store, create_task, lambda task_id: None,
                                communication_for=lambda agent_id: "none")
        def dispatch(run_id, assignment_id, request_id, provenance):
            return executor.dispatch(run_id, assignment_id, request_id)

        with mock.patch("team_wake.logging.exception") as unexpected:
            results = TeamWake(self.store, dispatch).wake(self.run_id, "worker")
        unexpected.assert_not_called()
        self.assertEqual([(item["status"], item["reason"]) for item in results],
                         [("skipped", "communication_none")])

    def test_closed_or_expired_runs_do_not_wake(self):
        self.record_prior_dispatch()
        self.message()
        wake = TeamWake(self.store, lambda *args: self.fail("closed run dispatched"))
        self.store.close_run(self.run_id, "lead")
        result = wake.wake(self.run_id)[0]
        self.assertEqual(result["reason"], "run_closed")
        self.assertEqual(set(result), {"event_id", "assignment_id", "status", "reason", "attempt"})

    def test_elapsed_run_limit_stops_wake(self):
        self.record_prior_dispatch()
        self.message()
        created = self.store.get_run(self.run_id)["created"]
        wake = TeamWake(self.store, lambda *args: self.fail("expired run dispatched"))
        with mock.patch("team_wake.time.time", return_value=created + 4000):
            self.assertEqual(wake.wake(self.run_id)[0]["reason"], "time_limit")


if __name__ == "__main__":
    unittest.main()
