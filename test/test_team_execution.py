"""Team execution tests use the durable store and fake only the task boundary."""
import os
import json
import hashlib
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))

from team_execution import TeamExecutionError, TeamExecutor
from teams import TeamStore


class TaskBoundary:
    def __init__(self):
        self.tasks = {}
        self.requests = []

    def create(self, request):
        self.requests.append(request)
        task_id = f"task-{len(self.requests)}"
        task = {"id": task_id, "status": "queued", "agentId": request["agentId"],
                "input": request["input"], "requestId": request["requestId"]}
        self.tasks[task_id] = task
        return 202, task

    def lookup(self, task_id):
        return self.tasks.get(task_id)

    def cancel(self, task):
        if task and task["status"] in ("queued", "running"):
            task["status"] = "cancelled"
        return task


class TeamExecutionTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.store = TeamStore(os.path.join(self.temp.name, "teams.db"))
        self.boundary = TaskBoundary()
        self.clock = [1000.0]
        self.role_specs = {
            "worker": {"id": "worker", "description": "Does the work.",
                       "instructions": "Worker registry instructions.", "delivery": "prepend",
                       "inputHeader": None},
            "reviewer": {"id": "reviewer", "description": "Reviews the work.",
                         "instructions": "Reviewer registry instructions.", "delivery": "prepend",
                         "inputHeader": None},
        }
        self.executor = TeamExecutor(self.store, self.boundary.create, self.boundary.lookup,
                                     clock=lambda: self.clock[0], role_for=self.role_for)
        self.run_id = self.store.create_run("Improve the product", "lead", [
            {"id": "worker", "agentId": "configured-worker", "role": "worker",
             "harness": "claude", "model": "model-a"},
            {"id": "reviewer", "agentId": "configured-reviewer", "role": "reviewer",
             "harness": "codex", "model": "model-b"},
        ], {"max_concurrency": 2, "max_elapsed_seconds": 90})["id"]
        self.created = self.store.get_run(self.run_id)["created"]
        self.clock[0] = self.created + 1
        self.store.set_phase(self.run_id, "lead", "specification", "Acceptance: behavior is correct", approved=True)
        self.store.set_phase(self.run_id, "lead", "build")
        self.first = self.store.assign(self.run_id, "lead", "worker", "Implement the accepted change")

    def role_for(self, _agent_id, role_id):
        role = self.role_specs.get(role_id)
        return {"role": role, "unresolved": role is None}

    def executor_with(self, capabilities):
        return TeamExecutor(self.store, self.boundary.create, self.boundary.lookup,
                            communication_for=lambda agent_id: capabilities.get(agent_id, "poll"),
                            clock=lambda: self.clock[0], role_for=self.role_for)

    def test_dispatch_persists_before_submission_and_reuses_request_id(self):
        result = self.executor.dispatch(self.run_id, self.first, "request-1")
        self.assertEqual(result["status"], "queued")
        self.assertEqual(len(self.boundary.requests), 1)
        self.assertEqual(self.boundary.requests[0]["agentId"], "configured-worker")
        expected = "team:" + hashlib.sha256(f"{self.run_id}\0request-1".encode()).hexdigest()
        self.assertEqual(self.boundary.requests[0]["requestId"], expected)
        self.assertIn("Worker registry instructions.", self.boundary.requests[0]["input"])
        self.assertIn("Role: worker", self.boundary.requests[0]["input"])
        self.assertNotIn("Implement only the assigned work", self.boundary.requests[0]["input"])
        retry = self.executor.dispatch(self.run_id, self.first, "request-1")
        self.assertEqual(retry["id"], result["id"])
        self.assertEqual(len(self.boundary.requests), 1)

    def test_idempotent_retry_does_not_rebuild_prompt_from_new_events(self):
        result = self.executor.dispatch(self.run_id, self.first, "request-1")
        original_prompt = self.boundary.requests[0]["input"]
        self.store.post_message(self.run_id, "lead", "worker", "A later note", assignment_id=self.first)
        retry = self.executor.dispatch(self.run_id, self.first, "request-1")
        self.assertEqual(retry["id"], result["id"])
        self.assertEqual(len(self.boundary.requests), 1)
        self.assertEqual(self.boundary.requests[0]["input"], original_prompt)

    def test_unknown_submission_is_not_replayed_until_startup_recovery(self):
        def uncertain(_request):
            raise TimeoutError("response lost")
        self.executor.create_task = uncertain
        with self.assertRaises(TeamExecutionError) as err:
            self.executor.dispatch(self.run_id, self.first, "request-unknown")
        self.assertEqual(err.exception.code, "submission_unknown")
        retry = self.executor.dispatch(self.run_id, self.first, "request-unknown")
        self.assertEqual(retry["status"], "submission_unknown")
        self.assertEqual(len(self.boundary.requests), 0)
        recovered = self.executor.recover(self.run_id)[0]
        self.assertEqual(recovered["status"], "interrupted")

    def test_dependency_requires_latest_revision_to_complete(self):
        dependent = self.store.assign(self.run_id, "lead", "reviewer", "Review implementation",
                                      dependencies=[self.first], purpose="implementation")
        with self.assertRaises(TeamExecutionError) as err:
            self.executor.dispatch(self.run_id, dependent, "review-1")
        self.assertEqual(err.exception.code, "dependency_not_ready")
        attempt = self.executor.dispatch(self.run_id, self.first, "request-1")
        self.boundary.tasks[attempt["task_id"]].update(status="completed", output="Implemented")
        self.executor.refresh(self.run_id, attempt["id"])
        self.store.assign(self.run_id, "lead", "worker", "Revise implementation")
        with self.assertRaises(TeamExecutionError) as err:
            self.executor.dispatch(self.run_id, dependent, "review-2")
        self.assertEqual(err.exception.code, "dependency_not_ready")

    def test_closed_run_refuses_dispatch(self):
        self.store.close_run(self.run_id, "lead", "Done")
        with self.assertRaises(TeamExecutionError) as err:
            self.executor.dispatch(self.run_id, self.first, "request-closed")
        self.assertEqual(err.exception.code, "run_closed")
        self.assertEqual(self.boundary.requests, [])

    def test_elapsed_run_limit_refuses_dispatch(self):
        self.clock[0] = self.created + 91
        with self.assertRaises(TeamExecutionError) as err:
            self.executor.dispatch(self.run_id, self.first, "request-expired")
        self.assertEqual(err.exception.code, "time_limit")
        self.assertEqual(self.boundary.requests, [])

    def test_recovery_marks_missing_task_interrupted_without_replay(self):
        attempt = self.executor.dispatch(self.run_id, self.first, "request-1")
        del self.boundary.tasks[attempt["task_id"]]
        recovered = self.executor.recover(self.run_id)[0]
        self.assertEqual(recovered["status"], "interrupted")
        result = recovered["result"]
        if isinstance(result, str):
            result = json.loads(result)
        self.assertFalse(result["replacement_context"]["native_session_resumed"])
        self.assertIn("request-1", recovered["request_id"])
        self.assertEqual(len(self.boundary.requests), 1)

    def test_startup_recovery_interrupts_preexisting_preparing_attempt(self):
        run = self.store.get_run(self.run_id)
        assignment = run["assignments"][0]
        self.store.prepare_attempt(self.run_id, self.first, "crashed-before-submit", "saved prompt",
                                   assignment_revision=assignment["revision"], purpose="implementation")
        recovered = self.executor.recover(self.run_id)[0]
        self.assertEqual(recovered["status"], "interrupted")
        self.assertEqual(self.boundary.requests, [])

    def test_timed_out_child_status_is_preserved(self):
        attempt = self.executor.dispatch(self.run_id, self.first, "request-timeout")
        self.boundary.tasks[attempt["task_id"]].update(status="timed_out", error="time limit")
        timed_out = self.executor.refresh(self.run_id, attempt["id"])
        self.assertEqual(timed_out["status"], "timed_out")

    def test_large_history_is_bounded_for_recovery_and_replacement_dispatch(self):
        for index in range(35):
            self.store.post_message(self.run_id, "lead", "worker", f"Message {index}: " + "m" * 3000,
                                    assignment_id=self.first)
        for index in range(3):
            prior = self.executor.dispatch(self.run_id, self.first, f"history-{index}")
            self.boundary.tasks[prior["task_id"]].update(status="completed", output=f"Result {index}: " + "r" * 12000)
            self.executor.refresh(self.run_id, prior["id"])
        lost = self.executor.dispatch(self.run_id, self.first, "history-lost")
        self.boundary.tasks.pop(lost["task_id"])
        interrupted = self.executor.recover(self.run_id)[-1]
        result = interrupted["result"]
        self.assertLessEqual(len(json.dumps(result, ensure_ascii=False).encode("utf-8")), 32768)
        context = result["replacement_context"]
        self.assertGreater(context["omitted_older_events"], 0)
        self.assertIn("Improve the product", context["objective"])
        replacement = self.executor.dispatch(self.run_id, self.first, "history-replacement")
        prompt = self.boundary.requests[-1]["input"]
        self.assertEqual(replacement["status"], "queued")
        self.assertLessEqual(len(prompt.encode("utf-8")), 256 * 1024)
        self.assertIn("older events omitted:", prompt)
        self.assertIn("retrieve the complete agreed", prompt)
        self.assertIn("AGENT_RELAY_TEAM_ID", prompt)
        self.assertIn('"native_session_resumed": false', prompt)

    def test_completed_task_eviction_does_not_rewrite_terminal_attempt(self):
        attempt = self.executor.dispatch(self.run_id, self.first, "request-1")
        self.boundary.tasks[attempt["task_id"]].update(status="completed", output="Done")
        terminal = self.executor.refresh(self.run_id, attempt["id"])
        self.boundary.tasks.clear()
        again = self.executor.refresh(self.run_id, attempt["id"])
        self.assertEqual(terminal["status"], "completed")
        self.assertEqual(again["status"], "completed")

    def test_large_task_output_is_durably_truncated_with_marker(self):
        attempt = self.executor.dispatch(self.run_id, self.first, "request-large")
        self.boundary.tasks[attempt["task_id"]].update(status="completed", output="x" * 50000)
        completed = self.executor.refresh(self.run_id, attempt["id"])
        result = completed["result"]
        self.assertEqual(completed["status"], "completed")
        self.assertTrue(result["recordTruncated"])
        self.assertTrue(result["outputTruncated"])
        self.assertLessEqual(len(json.dumps(result, ensure_ascii=False).encode("utf-8")), 32768)

    def test_replacement_prompt_carries_prior_result_without_claiming_resume(self):
        attempt = self.executor.dispatch(self.run_id, self.first, "request-1")
        self.boundary.tasks[attempt["task_id"]].update(status="completed", output="Implemented with evidence")
        self.executor.refresh(self.run_id, attempt["id"])
        second = self.executor.dispatch(self.run_id, self.first, "request-2")
        prompt = self.boundary.requests[-1]["input"]
        self.assertEqual(second["status"], "queued")
        self.assertIn("Implemented with evidence", prompt)
        self.assertIn("Acceptance: behavior is correct", prompt)
        self.assertIn('"native_session_resumed": false', prompt)

    def test_resume_prompt_names_the_checkpoint_and_runs_after_a_later_phase(self):
        attempt = self.executor.dispatch(self.run_id, self.first, "request-1")
        self.store.mark_interrupted(self.run_id, attempt["id"], {"reason": "restart"})
        self.store.resume_assignment(self.run_id, self.first, "b" * 40, attempt["id"])
        self.store.set_phase(self.run_id, "lead", "review")
        resumed = self.executor.dispatch(self.run_id, self.first, "resume-1")
        prompt = self.boundary.requests[-1]["input"]
        self.assertEqual(resumed["status"], "queued")
        self.assertIn("b" * 40, prompt)
        self.assertIn("STATE.md", prompt)
        self.assertIn("run the tests", prompt)
        self.assertIn("Do not push the relay branch", prompt)
        self.assertIn('"native_session_resumed": false', prompt)

    def test_research_can_dispatch_before_spec_approval_but_implementation_cannot(self):
        self.store.set_phase(self.run_id, "lead", "exploration", approved=False)
        research = self.store.assign(self.run_id, "lead", "worker", "Inspect the existing behavior", purpose="research")
        result = self.executor.dispatch(self.run_id, research, "research-1")
        self.assertEqual(result["status"], "queued")
        implementation = self.store.assign(self.run_id, "lead", "reviewer", "Implement the change")
        self.store.set_phase(self.run_id, "lead", "specification", "A changed acceptance spec", approved=False)
        with self.assertRaises(TeamExecutionError) as err:
            self.executor.dispatch(self.run_id, implementation, "implementation-1")
        self.assertEqual(err.exception.code, "phase_gate")


    def test_refusal_with_a_success_status_is_not_reported_as_accepted(self):
        self.executor.create_task = lambda request: (202, {"error": "not_created"})
        with self.assertRaises(TeamExecutionError) as err:
            self.executor.dispatch(self.run_id, self.first, "request-refused")
        self.assertEqual((err.exception.status, err.exception.code), (502, "not_created"))
        self.assertEqual(self.store.list_attempts(self.run_id)[0]["status"], "failed")
        self.executor.create_task = lambda request: (503, {"error": "busy"})
        with self.assertRaises(TeamExecutionError) as err:
            self.executor.dispatch(self.run_id, self.first, "request-busy")
        self.assertEqual(err.exception.status, 503)

    def test_clipped_event_body_requests_full_context(self):
        self.store.post_message(self.run_id, "lead", "worker", "x" * 6000, assignment_id=self.first)
        self.executor.dispatch(self.run_id, self.first, "clip-1")
        prompt = self.boundary.requests[-1]["input"]
        self.assertIn("[truncated]", prompt)
        self.assertIn("retrieve the complete agreed", prompt)

    def test_prompt_stays_under_the_command_input_cap(self):
        for index in range(40):
            self.store.post_message(self.run_id, "lead", "worker", f"Message {index}: " + "m" * 3000,
                                    assignment_id=self.first)
        prior = self.executor.dispatch(self.run_id, self.first, "history")
        self.boundary.tasks[prior["task_id"]].update(status="completed", output="r" * 12000)
        self.executor.refresh(self.run_id, prior["id"])
        with mock.patch.dict(os.environ, {"AGENT_RELAY_MAX_COMMAND_INPUT_BYTES": "8192"}):
            self.executor.dispatch(self.run_id, self.first, "bounded")
        prompt = self.boundary.requests[-1]["input"]
        self.assertLessEqual(len(prompt.encode("utf-8")), 8192)
        self.assertIn("older events omitted:", prompt)
        self.assertIn("retrieve the complete agreed", prompt)

    def test_reopened_run_dispatches_inside_the_refreshed_window(self):
        self.store.close_run(self.run_id, "lead", "Delivered")
        with mock.patch("teams._now", return_value=self.created + 100):
            self.store.reopen_run(self.run_id, "lead", "build")
        self.clock[0] = self.created + 105
        result = self.executor.dispatch(self.run_id, self.first, "reopen-1")
        self.assertEqual(result["status"], "queued")

    def test_addressed_follow_up_is_not_blocked_by_a_later_run_phase(self):
        first = self.executor.dispatch(self.run_id, self.first, "request-1")
        self.boundary.tasks[first["task_id"]].update(status="completed", output="Implemented")
        self.executor.refresh(self.run_id, first["id"])
        self.store.set_phase(self.run_id, "lead", "review")
        follow_up = self.executor.dispatch(self.run_id, self.first, "request-2")
        self.assertEqual(follow_up["status"], "queued")
        self.assertEqual(len(self.boundary.requests), 2)

    def test_none_participant_cannot_take_implementation_or_prototype_work(self):
        executor = self.executor_with({"configured-reviewer": "none"})
        implementation = self.store.assign(self.run_id, "lead", "reviewer", "Implement the change")
        with self.assertRaises(TeamExecutionError) as err:
            executor.dispatch(self.run_id, implementation, "none-implementation")
        self.assertEqual((err.exception.status, err.exception.code), (409, "communication_none"))
        self.assertIn("reviewer", err.exception.message)
        self.assertIn("configured-reviewer", err.exception.message)
        self.store.set_phase(self.run_id, "lead", "prototype")
        prototype = self.store.assign(self.run_id, "lead", "reviewer", "Prototype the change",
                                      purpose="prototype")
        with self.assertRaises(TeamExecutionError) as err:
            executor.dispatch(self.run_id, prototype, "none-prototype")
        self.assertEqual(err.exception.code, "communication_none")
        self.assertEqual(self.store.list_attempts(self.run_id), [])
        self.assertEqual(self.boundary.requests, [])

    def test_none_participant_takes_review_and_research_as_recorded_downgrades(self):
        executor = self.executor_with({"configured-reviewer": "none", "configured-worker": "none"})
        review = self.store.assign(self.run_id, "lead", "reviewer", "Review the change", purpose="review")
        attempt = executor.dispatch(self.run_id, review, "none-review")
        self.assertEqual((attempt["communication"], attempt["degraded"]), ("none", True))
        self.assertIn("cannot receive team messages", self.boundary.requests[-1]["input"])
        self.assertIn("blocker", self.boundary.requests[-1]["input"])
        self.store.set_phase(self.run_id, "lead", "review")
        research = self.store.assign(self.run_id, "lead", "worker", "Inspect the existing behavior",
                                     purpose="research")
        attempt = executor.dispatch(self.run_id, research, "none-research")
        self.assertEqual((attempt["communication"], attempt["degraded"]), ("none", True))
        self.assertEqual(len(self.boundary.requests), 2)

    def test_push_and_poll_participants_dispatch_without_a_downgrade(self):
        executor = self.executor_with({"configured-reviewer": "push", "configured-worker": "poll"})
        implementation = executor.dispatch(self.run_id, self.first, "poll-implementation")
        self.assertEqual((implementation["communication"], implementation["degraded"]), ("poll", False))
        review = self.store.assign(self.run_id, "lead", "reviewer", "Review the change", purpose="review")
        reviewed = executor.dispatch(self.run_id, review, "push-review")
        self.assertEqual((reviewed["communication"], reviewed["degraded"]), ("push", False))

    def test_recorded_attempt_is_returned_after_the_capability_turns_none(self):
        first = self.executor.dispatch(self.run_id, self.first, "request-replay")
        later = self.executor_with({"configured-worker": "none"})
        replay = later.dispatch(self.run_id, self.first, "request-replay")
        self.assertEqual(replay["id"], first["id"])
        self.assertEqual(len(self.boundary.requests), 1)

    def test_admission_refuses_none_implementation_before_any_side_effect(self):
        executor = self.executor_with({"configured-worker": "none"})
        with self.assertRaises(TeamExecutionError) as err:
            executor.admit(self.run_id, self.first, "admit-none")
        self.assertEqual((err.exception.status, err.exception.code), (409, "communication_none"))
        self.assertEqual(self.store.list_attempts(self.run_id), [])
        self.assertEqual(self.boundary.requests, [])
    def test_reviewer_receives_registry_instructions_not_the_old_literals(self):
        review = self.store.assign(self.run_id, "lead", "reviewer", "Review the change", purpose="review")
        attempt = self.executor.dispatch(self.run_id, review, "role-review")
        prompt = self.boundary.requests[-1]["input"]
        self.assertIn("Reviewer registry instructions.", prompt)
        self.assertIn("Role: reviewer", prompt)
        self.assertIn("get_team_inbox", prompt)
        self.assertNotIn("wait_team_messages", prompt)
        self.assertNotIn("Independently inspect the assigned work", prompt)
        self.assertEqual(attempt["roleUnresolved"], False)
        self.assertEqual(self.boundary.requests[-1]["_team_role"]["id"], "reviewer")
        self.assertTrue(self.boundary.requests[-1]["_team_role_precomposed"])

    def test_adapter_role_travels_on_the_task_not_in_the_prompt(self):
        self.role_specs["reviewer"] = {**self.role_specs["reviewer"], "delivery": "adapter"}
        review = self.store.assign(self.run_id, "lead", "reviewer", "Review the change", purpose="review")
        self.executor.dispatch(self.run_id, review, "adapter-review")
        request = self.boundary.requests[-1]
        self.assertEqual(request["_team_role"]["delivery"], "adapter")
        self.assertFalse(request["_team_role_precomposed"])
        self.assertNotIn("Reviewer registry instructions.", request["input"])
        self.assertIn("adapter role field", request["input"])

    def test_unsupported_role_is_refused_before_an_attempt(self):
        executor = TeamExecutor(
            self.store, self.boundary.create, self.boundary.lookup, clock=lambda: self.clock[0],
            role_for=lambda _agent, _role: {"error": ("role_not_supported",
                                                      "Participant role reviewer is not declared")})
        review = self.store.assign(self.run_id, "lead", "reviewer", "Review the change", purpose="review")
        with self.assertRaises(TeamExecutionError) as err:
            executor.dispatch(self.run_id, review, "bad-role")
        self.assertEqual((err.exception.status, err.exception.code), (409, "role_not_supported"))
        self.assertEqual(self.store.list_attempts(self.run_id), [])
        self.assertEqual(self.boundary.requests, [])
        with self.assertRaises(TeamExecutionError) as err:
            executor.admit(self.run_id, review, "bad-role-admit")
        self.assertEqual(err.exception.code, "role_not_supported")

    def test_unresolved_role_is_recorded_on_the_attempt(self):
        executor = TeamExecutor(
            self.store, self.boundary.create, self.boundary.lookup, clock=lambda: self.clock[0],
            role_for=lambda _agent, _role: {"role": None, "unresolved": True})
        review = self.store.assign(self.run_id, "lead", "reviewer", "Review the change", purpose="review")
        attempt = executor.dispatch(self.run_id, review, "legacy-role")
        self.assertTrue(attempt["roleUnresolved"])
        self.assertIn("roleUnresolved", self.boundary.requests[-1]["input"])
        self.assertNotIn("Reviewer registry instructions.", self.boundary.requests[-1]["input"])


if __name__ == "__main__":
    unittest.main()
