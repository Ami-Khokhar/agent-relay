"""Workflow engine tests: validation, scheduling, fan-out, retries, loops, cancel, resume."""
from __future__ import annotations

import json
import os
import shutil
import sys
import tempfile
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from relay_helpers import PRINT_ARGV, PYTHON, Relay

ECHO = "import sys; sys.stdout.write(sys.argv[1])"
# Fails the first time it runs, then succeeds: the mark file is the memory.
FLAKY = (
    "import os, sys, pathlib\n"
    "mark = pathlib.Path(os.environ['WF_MARK'])\n"
    "if mark.exists():\n"
    "    print('recovered')\n"
    "else:\n"
    "    mark.write_text('1')\n"
    "    sys.stderr.write('transient failure')\n"
    "    sys.exit(1)\n"
)
# Reports a finding on the first call and none afterwards, so `repeat` can watch it.
COUNTING = (
    "import os, sys, pathlib\n"
    "counter = pathlib.Path(os.environ['WF_COUNT'])\n"
    "rounds = int(counter.read_text()) if counter.exists() else 0\n"
    "counter.write_text(str(rounds + 1))\n"
    "print('findings: %d' % (1 if rounds == 0 else 0))\n"
)
EXIT_ON_FAIL = (
    "import sys\n"
    "print(sys.argv[1])\n"
    "sys.exit(1 if sys.argv[1].startswith('FAIL') else 0)\n"
)
# A CLI-shaped failure: banner lines first, the real cause last, on a line long enough that
# keeping the whole transcript would flood the caller.
BANNER_THEN_ERROR = (
    "import sys\n"
    "for line in ('Reading additional input from stdin...', 'compiling excuses',\n"
    "             'still working'):\n"
    "    sys.stderr.write(line + '\\n')\n"
    "sys.stderr.write(\"ERROR: usage limit; try again at 4:40 PM \" + 'x' * 8000 + '\\n')\n"
    "sys.exit(1)\n"
)
SLOW = "import time; time.sleep(30)"

TERMINAL = ("completed", "failed", "cancelled")


def echo(agent_id="echo"):
    return {"id": agent_id, "command": PYTHON, "args": ["-c", ECHO]}


def optioned():
    """An agent that echoes its argv, so a test can see which option args were added."""
    return {"id": "optioned", "command": PYTHON, "args": [*PRINT_ARGV],
            "options": {"effort": {"low": ["--low"], "high": ["--high"]}}}


def run(relay, spec):
    """Submit a workflow and poll it to a terminal state."""
    status, submitted = relay.request("POST", "/v1/workflows", spec)
    if status != 202:
        raise AssertionError(f"submit returned {status}: {submitted}")
    return wait(relay, submitted["id"])


def wait(relay, workflow_id, timeout=20):
    deadline = time.time() + timeout
    while time.time() < deadline:
        _, view = relay.request("GET", f"/v1/workflows/{workflow_id}")
        if view.get("status") in TERMINAL:
            return view
        time.sleep(0.02)
    raise RuntimeError("workflow did not finish")


def steps_of(workflow):
    return {step["id"]: step for step in workflow["steps"]}


def feed(relay, session_id, after=None):
    """The session's change feed, oldest first, from ``after`` (or the beginning)."""
    query = f"/v1/workflows/events?sessionId={session_id}"
    if after is not None:
        query += f"&after={after}"
    status, body = relay.request("GET", query)
    if status != 200:
        raise AssertionError(f"the change feed returned {status}: {body}")
    return body["events"]


class WorkflowTests(unittest.TestCase):
    def setUp(self):
        self.state = tempfile.mkdtemp(prefix="a2a-relay-wf-state-")
        self.data = tempfile.mkdtemp(prefix="a2a-relay-wf-data-")
        self.relays = []

    def tearDown(self):
        for relay in self.relays:
            relay.close()
        shutil.rmtree(self.state, ignore_errors=True)
        shutil.rmtree(self.data, ignore_errors=True)

    def start(self, agents, env=None):
        relay = Relay(agents, env={"AGENT_RELAY_STATE_DIR": self.state, **(env or {})})
        self.relays.append(relay)
        return relay

    def stop(self, relay):
        relay.close()
        self.relays.remove(relay)

    def path(self, name):
        return os.path.join(self.data, name)

    # ------------------------------------------------------------------ pipeline

    def test_runs_a_linear_pipeline_and_threads_each_output_into_the_next_input(self):
        relay = self.start(echo())
        workflow = run(relay, {"name": "pipeline", "steps": [
            {"id": "draft", "agentId": "echo", "input": "alpha"},
            {"id": "polish", "agentId": "echo", "needs": ["draft"],
             "input": "polish({{draft.output}})"},
        ]})
        self.assertEqual(workflow["status"], "completed")
        self.assertRegex(workflow["id"], r"^wf-[0-9a-f]{32}$")
        finished = steps_of(workflow)
        self.assertEqual(finished["draft"]["output"], "alpha")
        self.assertEqual(finished["polish"]["output"], "polish(alpha)")
        self.assertEqual(finished["polish"]["attempts"], 1)
        code, history = relay.request("GET", "/v1/history/tasks?workflowId=" + workflow["id"])
        self.assertEqual(code, 200)
        self.assertEqual({row["stepId"] for row in history["tasks"]}, {"draft", "polish"})
        self.assertEqual(relay.request("GET", "/v1/history/usage?workflowId=" + workflow["id"])[1]
                         ["byWorkflow"][0]["taskCount"], 2)

    def test_a_bare_step_id_renders_the_same_output(self):
        relay = self.start(echo())
        workflow = run(relay, {"steps": [
            {"id": "one", "agentId": "echo", "input": "x"},
            {"id": "two", "agentId": "echo", "needs": ["one"], "input": "[{{one}}]"},
        ]})
        self.assertEqual(steps_of(workflow)["two"]["output"], "[x]")

    def test_runs_independent_steps_concurrently_and_shares_one_session_id(self):
        relay = self.start(echo())
        status, submitted = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "left", "agentId": "echo", "input": "L"},
            {"id": "right", "agentId": "echo", "input": "R"},
        ]})
        self.assertEqual(status, 202)
        workflow = wait(relay, submitted["id"])
        self.assertEqual(workflow["status"], "completed")
        session_id = workflow["sessionId"]
        _, tasks = relay.request("GET", f"/v1/tasks?sessionId={session_id}")
        self.assertEqual(len(tasks["tasks"]), 2)
        self.assertEqual({task["sessionId"] for task in tasks["tasks"]}, {session_id})

    def test_long_poll_returns_once_the_run_reaches_a_terminal_state(self):
        relay = self.start(echo())
        _, submitted = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "only", "agentId": "echo", "input": "fast"},
        ]})
        status, view = relay.request(
            "GET", f"/v1/workflows/{submitted['id']}?waitMs=8000")
        self.assertEqual(status, 200)
        self.assertIn(view["status"], TERMINAL)
        self.assertEqual(view["spec"]["steps"][0]["input"], "fast")

    # ----------------------------------------------------------------- change feed

    def test_streams_each_step_completion_in_order_with_rising_seq(self):
        relay = self.start(echo())
        status, submitted = relay.request("POST", "/v1/workflows", {"name": "feed", "steps": [
            {"id": "first", "agentId": "echo", "input": "one"},
            {"id": "second", "agentId": "echo", "needs": ["first"], "input": "two"},
        ]})
        self.assertEqual(status, 202)
        session_id = submitted["sessionId"]
        events, after = [], 0
        deadline = time.time() + 20
        while time.time() < deadline:
            status, body = relay.request(
                "GET", f"/v1/workflows/events?sessionId={session_id}&after={after}&waitMs=8000")
            self.assertEqual(status, 200, body)
            events.extend(body["events"])
            if body["events"]:
                after = body["events"][-1]["seq"]
            seen = {(event["stepId"], event["newStatus"]) for event in events}
            if ("first", "completed") in seen and ("second", "completed") in seen:
                break
        else:
            self.fail(f"the feed never reported both steps completed: {events}")

        completed = [event for event in events
                     if event["stepId"] and event["newStatus"] == "completed"]
        self.assertEqual([event["stepId"] for event in completed], ["first", "second"])
        self.assertEqual([event["oldStatus"] for event in completed], ["running", "running"])
        self.assertEqual({event["workflowId"] for event in events}, {submitted["id"]})
        seqs = [event["seq"] for event in events]
        self.assertEqual(seqs, sorted(seqs))
        self.assertEqual(len(seqs), len(set(seqs)))

    def test_an_ended_wait_returns_no_events_and_an_overlong_wait_is_refused_as_for_get_workflow(self):
        relay = self.start(echo())
        started = time.time()
        status, body = relay.request(
            "GET", "/v1/workflows/events?sessionId=lonely&after=0&waitMs=300")
        self.assertEqual(status, 200)
        self.assertEqual(body["events"], [])
        self.assertGreaterEqual(time.time() - started, 0.2)

        # An overlong wait is refused exactly as GET /v1/workflows/:id refuses one.
        status, get_body = relay.request(
            "GET", "/v1/workflows/wf-00000000000000000000000000000000?waitMs=900000")
        self.assertEqual((status, get_body["error"]), (400, "invalid_wait"))
        status, feed_body = relay.request(
            "GET", "/v1/workflows/events?sessionId=lonely&after=0&waitMs=900000")
        self.assertEqual((status, feed_body["error"]), (400, "invalid_wait"))

        status, body = relay.request("GET", "/v1/workflows/events?after=0&waitMs=100")
        self.assertEqual((status, body["error"]), (400, "invalid_session_id"))
        status, body = relay.request(
            "GET", "/v1/workflows/events?sessionId=lonely&after=-1&waitMs=100")
        self.assertEqual((status, body["error"]), (400, "invalid_after"))
        status, body = relay.request(
            "GET", "/v1/workflows/events?sessionId=lonely&after=1.5&waitMs=100")
        self.assertEqual((status, body["error"]), (400, "invalid_after"))

    # -------------------------------------------------------------------- fan-out

    def test_fans_out_with_foreach_and_passes_the_array_to_the_next_step(self):
        relay = self.start(echo())
        workflow = run(relay, {"steps": [
            {"id": "fan", "agentId": "echo", "foreach": ["one", "two"],
             "input": "item={{item}} index={{index}}"},
            {"id": "collect", "agentId": "echo", "needs": ["fan"],
             "input": "collected={{fan.output}}"},
        ]})
        self.assertEqual(workflow["status"], "completed")
        finished = steps_of(workflow)
        self.assertEqual(finished["fan"]["output"],
                         json.dumps(["item=one index=0", "item=two index=1"]))
        self.assertEqual(len(finished["fan"]["taskIds"]), 2)
        self.assertEqual(finished["collect"]["output"],
                         'collected=["item=one index=0", "item=two index=1"]')

    def test_a_failed_foreach_step_keeps_the_array_shape_and_names_the_failing_task(self):
        relay = self.start([
            {"id": "gate", "command": PYTHON, "args": ["-c", EXIT_ON_FAIL]},
            {"id": "silent", "command": PYTHON, "args": ["-c", "import sys; sys.exit(1)"]},
        ])
        workflow = run(relay, {"steps": [
            {"id": "fan", "agentId": "gate", "foreach": ["ok", "FAIL item"],
             "input": "{{item}}"},
        ]})
        self.assertEqual(workflow["status"], "failed")
        fan = steps_of(workflow)["fan"]
        self.assertEqual(fan["status"], "failed")
        # A caller parses foreach output as JSON, including on the failing run.
        self.assertEqual(json.loads(fan["output"]), ["ok", "FAIL item"])
        self.assertEqual(len(fan["taskIds"]), 2)
        tasks = [relay.request("GET", f"/v1/tasks/{task_id}")[1] for task_id in fan["taskIds"]]
        failed = [task for task in tasks if task["status"] == "failed"]
        # Which item failed stays reachable: its id is in taskIds, its error in errorDetail.
        self.assertEqual([task["id"] for task in failed], [fan["taskIds"][1]])
        self.assertEqual(fan["errorDetail"], failed[0]["error"])
        self.assertIn(fan["errorDetail"], fan["error"])

        # A failing item that wrote no stdout still holds its position in the array.
        silent = run(relay, {"steps": [
            {"id": "fan", "agentId": "silent", "foreach": ["one", "two"],
             "input": "{{item}}"},
        ]})
        quiet = steps_of(silent)["fan"]
        self.assertEqual(quiet["status"], "failed")
        self.assertEqual(json.loads(quiet["output"]), ["", ""])
        self.assertEqual(len(json.loads(quiet["output"])), 2)

    # --------------------------------------------------------- failure and retry

    def test_skips_downstream_steps_when_a_dependency_fails(self):
        relay = self.start({"id": "gate", "command": PYTHON,
                            "args": ["-c", EXIT_ON_FAIL]})
        workflow = run(relay, {"steps": [
            {"id": "boom", "agentId": "gate", "input": "FAIL this"},
            {"id": "after", "agentId": "gate", "needs": ["boom"], "input": "later"},
        ]})
        self.assertEqual(workflow["status"], "failed")
        # The run's error carries the failed step's short cause: the last lines of the
        # agent's stderr ("Agent exited with 1") and output ("FAIL this").
        self.assertEqual(workflow["error"], "step boom failed: Agent exited with 1\nFAIL this")
        finished = steps_of(workflow)
        self.assertEqual(finished["boom"]["status"], "failed")
        self.assertEqual(finished["after"]["status"], "skipped")
        self.assertEqual(finished["after"]["error"], "dependency_not_completed")
        self.assertEqual(finished["after"]["taskIds"], [])

    def test_retries_a_failed_step_once_before_giving_up(self):
        mark = self.path("retry-mark")
        relay = self.start({"id": "flaky", "command": PYTHON, "args": ["-c", FLAKY],
                            "env": {"WF_MARK": mark}})
        workflow = run(relay, {"steps": [
            {"id": "once", "agentId": "flaky", "input": "go", "retries": 1},
        ]})
        self.assertEqual(workflow["status"], "completed")
        finished = steps_of(workflow)
        self.assertEqual(finished["once"]["attempts"], 2)
        self.assertEqual(finished["once"]["output"], "recovered")

    def test_fails_a_step_when_every_retry_is_spent(self):
        relay = self.start({"id": "gate", "command": PYTHON,
                            "args": ["-c", EXIT_ON_FAIL]})
        workflow = run(relay, {"steps": [
            {"id": "doomed", "agentId": "gate", "input": "FAIL always", "retries": 2},
        ]})
        self.assertEqual(workflow["status"], "failed")
        finished = steps_of(workflow)
        self.assertEqual(finished["doomed"]["status"], "failed")
        self.assertEqual(finished["doomed"]["attempts"], 3)

    def test_a_failed_step_shows_the_last_lines_the_agent_printed(self):
        relay = self.start({"id": "noisy", "command": PYTHON, "args": ["-c", BANNER_THEN_ERROR]})
        workflow = run(relay, {"steps": [
            {"id": "codex", "agentId": "noisy", "input": "go"},
        ]})
        self.assertEqual(workflow["status"], "failed")
        error = steps_of(workflow)["codex"]["error"]
        self.assertIn("usage limit", error)
        # The banner is the first line the agent printed; the cause is the last, and the
        # long tail is capped so the summary stays short.
        self.assertNotIn("Reading additional input from stdin", error)
        self.assertLess(len(error), 3000)
        # The run's own error carries the same cause, not just the step id.
        self.assertIn("usage limit", workflow["error"])

    def test_a_quota_failure_is_named_agent_quota_with_its_retry_time(self):
        relay = self.start({"id": "noisy", "command": PYTHON, "args": ["-c", BANNER_THEN_ERROR]})
        workflow = run(relay, {"steps": [
            {"id": "codex", "agentId": "noisy", "input": "go"},
        ]})
        error = steps_of(workflow)["codex"]["error"]
        self.assertTrue(error.startswith("agent_quota: "), error)
        self.assertIn("try again at 4:40 PM", error)

    def test_unrelated_quota_prose_does_not_relabel_a_failed_step(self):
        for diagnostic, output in (("SyntaxError: invalid syntax", "usage limit and quota docs"),
                                   ("Editing quota and rate-limiter docs\nSyntaxError: bad edit", "")):
            with self.subTest(diagnostic=diagnostic):
                script = "import sys; sys.stderr.write(%r); print(%r); sys.exit(1)" % (diagnostic, output)
                relay = self.start({"id": "broken", "command": PYTHON, "args": ["-c", script]})
                workflow = run(relay, {"steps": [{"id": "source", "agentId": "broken", "input": "go"}]})
                step = steps_of(workflow)["source"]
                self.assertEqual(step["status"], "failed")
                self.assertIn("SyntaxError", step["error"])
                self.assertFalse(step["error"].startswith("agent_quota:"), step["error"])
                self.stop(relay)

    def test_source_line_429_does_not_label_a_failure_as_quota(self):
        for diagnostic in ("src/app.py:429:1: E501 line too long",
                           'File "src/app.py", line 429\nValueError: bad input'):
            with self.subTest(diagnostic=diagnostic):
                script = "import sys; sys.stderr.write(%r); sys.exit(1)" % diagnostic
                relay = self.start({"id": "broken", "command": PYTHON, "args": ["-c", script]})
                workflow = run(relay, {"steps": [{"id": "source", "agentId": "broken", "input": "go"}]})
                step = steps_of(workflow)["source"]
                self.assertEqual(step["status"], "failed")
                self.assertIn("429", step["error"])
                self.assertFalse(step["error"].startswith("agent_quota:"), step["error"])
                self.stop(relay)

    def test_stdout_only_limit_text_does_not_classify_the_task_error(self):
        script = "import sys; print('429 too many requests'); sys.exit(1)"
        relay = self.start({"id": "broken", "command": PYTHON, "args": ["-c", script]})
        workflow = run(relay, {"steps": [{"id": "source", "agentId": "broken", "input": "go"}]})
        step = steps_of(workflow)["source"]
        self.assertEqual(step["status"], "failed")
        self.assertEqual(step["errorDetail"], "Agent exited with 1")
        self.assertIn("429 too many requests", step["output"])
        self.assertFalse(step["error"].startswith("agent_quota:"), step["error"])

    def test_a_timed_out_step_labels_limit_text_printed_on_stdout(self):
        # The fail path above keeps stdout out of the classification. A timeout merges the
        # bounded tail of both captured streams into the task error, so limit text printed
        # only on stdout does set the label there. The 429 comes after more output than the
        # byte cap keeps, so only the tail the timeout path captures still carries it.
        script = ("import sys, time\n"
                  "sys.stdout.write('HEAD-MARKER' * 40 + '\\n')\n"
                  "sys.stdout.write('429 too many requests\\n')\n"
                  "sys.stdout.flush()\n"
                  "time.sleep(30)\n")
        relay = self.start({"id": "limited", "command": PYTHON, "args": ["-c", script]},
                           env={"A2A_RELAY_MAX_OUTPUT_BYTES": "32"})
        workflow = run(relay, {"steps": [
            {"id": "source", "agentId": "limited", "input": "go", "timeoutMs": 300},
        ]})
        self.assertEqual(workflow["status"], "failed")
        step = steps_of(workflow)["source"]
        self.assertEqual(step["status"], "failed")
        self.assertIn("429 too many requests", step["errorDetail"])
        self.assertTrue(step["error"].startswith("agent_quota: "), step["error"])
        self.assertTrue(step["errorDetail"].startswith("Agent exceeded 300 ms"), step["errorDetail"])

    def test_limit_diagnostic_before_traceback_still_labels_the_cause(self):
        for diagnostic in ("quota exceeded", "quota reached", "usage limit", "rate-limit",
                           "too many requests", "HTTP 429", "HTTP/1.1 429", "status:429",
                           "error=429", "code 429"):
            with self.subTest(diagnostic=diagnostic):
                stderr = diagnostic + "\ntrace one\ntrace two\ntrace three\ntrace four"
                script = "import sys; sys.stderr.write(%r); sys.exit(1)" % stderr
                relay = self.start({"id": "limited", "command": PYTHON, "args": ["-c", script]})
                workflow = run(relay, {"steps": [{"id": "source", "agentId": "limited", "input": "go"}]})
                step = steps_of(workflow)["source"]
                self.assertTrue(step["error"].startswith("agent_quota:"), step["error"])
                self.assertIn(diagnostic, step["errorDetail"])
                self.assertIn("agent_quota:", workflow["error"])
                self.stop(relay)

    def test_run_cause_prefers_a_failed_step_over_an_earlier_skipped_dependent(self):
        relay = self.start({"id": "broken", "command": PYTHON,
                            "args": ["-c", "import sys; sys.stderr.write('real diagnostic'); sys.exit(1)"]})
        workflow = run(relay, {"steps": [
            {"id": "dependent", "agentId": "broken", "needs": ["source"], "input": "never"},
            {"id": "source", "agentId": "broken", "input": "go"}]})
        self.assertEqual(workflow["status"], "failed")
        self.assertEqual(steps_of(workflow)["dependent"]["status"], "skipped")
        self.assertEqual(steps_of(workflow)["source"]["status"], "failed")
        self.assertTrue(workflow["error"].startswith("step source failed:"), workflow["error"])
        self.assertIn("real diagnostic", workflow["error"])

    def test_the_full_stderr_stays_available_as_error_detail(self):
        relay = self.start({"id": "noisy", "command": PYTHON, "args": ["-c", BANNER_THEN_ERROR]})
        _, submitted = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "codex", "agentId": "noisy", "input": "go"},
        ]})
        workflow = wait(relay, submitted["id"])
        step = steps_of(workflow)["codex"]
        self.assertIn("usage limit", step["error"])
        # The single-run view keeps the whole transcript behind its own field.
        self.assertIn("Reading additional input from stdin", step["errorDetail"])
        self.assertIn("try again at 4:40 PM", step["errorDetail"])
        self.assertGreater(len(step["errorDetail"]), len(step["error"]))
        # The list summary carries the short cause only.
        _, listing = relay.request("GET", "/v1/workflows")
        listed = listing["workflows"][0]["steps"][0]
        self.assertNotIn("errorDetail", listed)
        self.assertNotIn("output", listed)
        # attemptTimes is a run-view field: the list view leaves it out, the run view has it.
        self.assertNotIn("attemptTimes", listed)
        self.assertIn("attemptTimes", step)

    # -------------------------------------------------------- summary and step views

    def test_summary_view_reports_size_and_first_line_without_the_spec_or_full_output(self):
        relay = self.start(echo())
        _, submitted = relay.request("POST", "/v1/workflows", {"name": "sum", "steps": [
            {"id": "big", "agentId": "echo", "input": "headline report\n" + "filler " * 2000},
        ]})
        workflow = wait(relay, submitted["id"])
        self.assertEqual(workflow["status"], "completed")
        status, summary = relay.request("GET", f"/v1/workflows/{submitted['id']}?view=summary")
        self.assertEqual(status, 200)
        self.assertNotIn("spec", summary)
        self.assertEqual(summary["id"], submitted["id"])
        self.assertEqual(summary["status"], "completed")
        step = steps_of(summary)["big"]
        self.assertEqual(step["agentId"], "echo")
        self.assertEqual(step["status"], "completed")
        self.assertEqual(step["attempts"], 1)
        self.assertIsNotNone(step["startedAt"])
        self.assertIsNotNone(step["finishedAt"])
        full_step = steps_of(workflow)["big"]
        self.assertEqual(step["attemptTimes"], full_step["attemptTimes"])
        self.assertEqual(step["outputChars"], len(full_step["output"]))
        self.assertEqual(step["firstLine"], full_step["output"].splitlines()[0])
        self.assertNotIn("output", step)
        self.assertNotIn("errorDetail", step)
        self.assertLess(len(json.dumps(summary)), len(json.dumps(workflow)))

    def test_summary_caps_first_lines_only_above_the_limit_and_can_select_one_step(self):
        relay = self.start(echo())
        cases = [("x" * 200, "x" * 200),
                 ("x" * 201, "x" * 199 + "…"),
                 ("x" * 8000, "x" * 199 + "…")]
        for text, expected in cases:
            with self.subTest(output_chars=len(text)):
                workflow = run(relay, {"steps": [
                    {"id": "big", "agentId": "echo", "input": text},
                    {"id": "other", "agentId": "echo", "input": "small"},
                ]})
                for selector in ("view=summary", "view=summary&step=big"):
                    with self.subTest(selector=selector):
                        status, summary = relay.request(
                            "GET", f"/v1/workflows/{workflow['id']}?{selector}")
                        self.assertEqual(status, 200)
                        step = steps_of(summary)["big"]
                        self.assertEqual(step["firstLine"], expected)
                        self.assertEqual(step["outputChars"], len(text))
                        self.assertNotIn("output", step)
                        self.assertNotIn("taskIds", step)
                        self.assertLess(len(json.dumps(summary)), 2000)
                        if "step=" in selector:
                            self.assertEqual([s["id"] for s in summary["steps"]], ["big"])
                self.assertEqual(steps_of(workflow)["big"]["output"], text)

    def test_an_unknown_step_is_refused_before_long_polling_an_unfinished_run(self):
        relay = self.start({"id": "slow", "command": PYTHON, "args": ["-c", SLOW]})
        _, workflow = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "only", "agentId": "slow", "input": "wait"},
        ]})
        started = time.monotonic()
        status, body = relay.request(
            "GET", f"/v1/workflows/{workflow['id']}?step=absent&waitMs=8000")
        self.assertEqual((status, body["error"]), (404, "unknown_step"))
        self.assertLess(time.monotonic() - started, 3)
        _, current = relay.request("GET", f"/v1/workflows/{workflow['id']}")
        self.assertNotIn(current["status"], TERMINAL)

    def test_step_view_returns_that_one_steps_full_output(self):
        relay = self.start(echo())
        _, submitted = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "one", "agentId": "echo", "input": "alpha"},
            {"id": "two", "agentId": "echo", "needs": ["one"], "input": "beta " + "x" * 3000},
        ]})
        workflow = wait(relay, submitted["id"])
        status, view = relay.request("GET", f"/v1/workflows/{submitted['id']}?step=two")
        self.assertEqual(status, 200)
        self.assertNotIn("spec", view)
        self.assertEqual([step["id"] for step in view["steps"]], ["two"])
        picked = view["steps"][0]
        full = steps_of(workflow)["two"]
        self.assertEqual(picked["output"], full["output"])
        self.assertEqual(picked["taskIds"], full["taskIds"])
        self.assertGreater(len(picked["output"]), 3000)

    def test_step_view_keeps_a_failed_steps_full_error_detail(self):
        relay = self.start({"id": "noisy", "command": PYTHON, "args": ["-c", BANNER_THEN_ERROR]})
        _, submitted = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "codex", "agentId": "noisy", "input": "go"},
        ]})
        wait(relay, submitted["id"])
        status, view = relay.request("GET", f"/v1/workflows/{submitted['id']}?step=codex")
        self.assertEqual(status, 200)
        step = view["steps"][0]
        self.assertIn("Reading additional input from stdin", step["errorDetail"])

    def test_both_selectors_survive_a_long_poll_and_bad_selectors_are_refused(self):
        relay = self.start(echo())
        _, submitted = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "only", "agentId": "echo", "input": "fast"},
        ]})
        status, summary = relay.request(
            "GET", f"/v1/workflows/{submitted['id']}?view=summary&waitMs=8000")
        self.assertEqual(status, 200)
        self.assertIn(summary["status"], TERMINAL)
        self.assertNotIn("spec", summary)
        self.assertEqual(steps_of(summary)["only"]["firstLine"], "fast")
        self.assertNotIn("output", steps_of(summary)["only"])

        status, picked = relay.request(
            "GET", f"/v1/workflows/{submitted['id']}?step=only&waitMs=8000")
        self.assertEqual(status, 200)
        self.assertEqual(picked["steps"][0]["output"], "fast")

        status, body = relay.request("GET", f"/v1/workflows/{submitted['id']}?view=full")
        self.assertEqual((status, body["error"]), (400, "invalid_view"))
        status, body = relay.request("GET", f"/v1/workflows/{submitted['id']}?step=has+space")
        self.assertEqual((status, body["error"]), (400, "invalid_step"))
        status, body = relay.request("GET", f"/v1/workflows/{submitted['id']}?step=absent")
        self.assertEqual((status, body["error"]), (404, "unknown_step"))

    def test_get_workflow_without_selectors_keeps_the_full_view(self):
        """Guard: the default view still carries the spec and each step's full output."""
        relay = self.start(echo())
        _, submitted = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "only", "agentId": "echo", "input": "detail"},
        ]})
        workflow = wait(relay, submitted["id"])
        self.assertEqual(workflow["spec"]["steps"][0]["input"], "detail")
        self.assertEqual(steps_of(workflow)["only"]["output"], "detail")

    # ---------------------------------------------------------------- step timing

    def test_gives_each_step_and_each_attempt_its_own_time_window(self):
        mark = self.path("times-mark")
        relay = self.start([
            echo(),
            {"id": "flaky", "command": PYTHON, "args": ["-c", FLAKY],
             "env": {"WF_MARK": mark}},
        ])
        status, submitted = relay.request("POST", "/v1/workflows", {"name": "times", "steps": [
            {"id": "one", "agentId": "echo", "input": "alpha"},
            {"id": "two", "agentId": "flaky", "needs": ["one"], "input": "beta",
             "retries": 1},
        ]})
        self.assertEqual(status, 202)
        # Nothing has run yet, so every window is still empty.
        for step in submitted["steps"]:
            self.assertIn("startedAt", step)
            self.assertIn("finishedAt", step)
            self.assertIsNone(step["startedAt"])
            self.assertIsNone(step["finishedAt"])

        workflow = wait(relay, submitted["id"])
        self.assertEqual(workflow["status"], "completed")
        first, second = steps_of(workflow)["one"], steps_of(workflow)["two"]
        for step in (first, second):
            self.assertIsNotNone(step["startedAt"])
            self.assertIsNotNone(step["finishedAt"])
            self.assertLessEqual(step["startedAt"], step["finishedAt"])
        self.assertLessEqual(first["startedAt"], second["startedAt"])
        self.assertLessEqual(first["finishedAt"], second["startedAt"])

        self.assertEqual(second["attempts"], 2)
        windows = second["attemptTimes"]
        self.assertEqual(len(windows), second["attempts"])
        for window in windows:
            self.assertIsNotNone(window["startedAt"])
            self.assertIsNotNone(window["finishedAt"])
            self.assertLessEqual(window["startedAt"], window["finishedAt"])
        self.assertLessEqual(windows[0]["startedAt"], windows[1]["startedAt"])
        self.assertLessEqual(windows[0]["finishedAt"], windows[1]["startedAt"])

    # ---------------------------------------------------------- per-step task options

    def test_passes_step_options_through_to_the_child_task(self):
        relay = self.start(optioned())
        workflow = run(relay, {"steps": [
            {"id": "only", "agentId": "optioned", "input": "go", "options": {"effort": "high"}},
        ]})
        self.assertEqual(workflow["status"], "completed")
        self.assertEqual(steps_of(workflow)["only"]["output"], json.dumps(["--high", "go"]))

    def test_fails_a_step_whose_agent_cannot_run_read_only(self):
        relay = self.start(echo())
        workflow = run(relay, {"steps": [
            {"id": "only", "agentId": "echo", "input": "go", "readOnly": True},
        ]})
        self.assertEqual(workflow["status"], "failed")
        error = steps_of(workflow)["only"]["error"]
        self.assertTrue(error.startswith("read_only_unsupported: "), error)
        self.assertIn("no readOnly profile", error)

    def test_a_rejected_attempt_is_timed_while_a_skipped_step_keeps_null_timestamps(self):
        # The documented contract: startedAt marks the attempt the relay began, so a step
        # that failed before submitting a task still carries a window while attempts and
        # attemptTimes stay empty; a step that never started keeps both null.
        relay = self.start(echo())
        workflow = run(relay, {"steps": [
            {"id": "only", "agentId": "echo", "input": "go", "readOnly": True},
            {"id": "after", "agentId": "echo", "needs": ["only"], "input": "never"},
        ]})
        self.assertEqual(workflow["status"], "failed")
        steps = steps_of(workflow)
        rejected = steps["only"]
        self.assertEqual(rejected["status"], "failed")
        self.assertIsNotNone(rejected["startedAt"])
        self.assertIsNotNone(rejected["finishedAt"])
        self.assertLessEqual(rejected["startedAt"], rejected["finishedAt"])
        self.assertEqual(rejected["attempts"], 0)
        self.assertEqual(rejected["attemptTimes"], [])
        skipped = steps["after"]
        self.assertEqual(skipped["status"], "skipped")
        self.assertIsNone(skipped["startedAt"])
        self.assertIsNone(skipped["finishedAt"])
        self.assertEqual(skipped["attempts"], 0)
        self.assertEqual(skipped["attemptTimes"], [])

    def test_a_foreach_attempt_refused_after_some_items_counts_no_attempt(self):
        # attempts/attemptTimes count only an attempt whose every task was submitted. A later
        # item refused after earlier items were submitted aborts them and leaves both at zero,
        # which is what the docs say; the step still reports the attempt's window.
        relay = self.start(echo(), env={"A2A_RELAY_MAX_COMMAND_INPUT_BYTES": "8"})
        workflow = run(relay, {"steps": [
            {"id": "fan", "agentId": "echo", "input": "{{item}}",
             "foreach": ["short", "a-very-long-item"]},
        ]})
        self.assertEqual(workflow["status"], "failed")
        fan = steps_of(workflow)["fan"]
        self.assertEqual(fan["status"], "failed")
        self.assertIn("command_input_too_large", fan["error"])
        self.assertIsNotNone(fan["startedAt"])
        self.assertIsNotNone(fan["finishedAt"])
        self.assertEqual(fan["attempts"], 0)
        self.assertEqual(fan["attemptTimes"], [])

    # --------------------------------------------------------------------- loops

    def test_repeats_a_step_until_its_output_matches(self):
        relay = self.start({"id": "review", "command": PYTHON, "args": ["-c", COUNTING],
                            "env": {"WF_COUNT": self.path("rounds-pass")}})
        workflow = run(relay, {"steps": [
            {"id": "check", "agentId": "review", "input": "review",
             "repeat": {"max": 3, "untilOutputMatches": r"findings: 0"}},
        ]})
        self.assertEqual(workflow["status"], "completed")
        finished = steps_of(workflow)
        self.assertEqual(finished["check"]["attempts"], 2)
        self.assertEqual(finished["check"]["output"], "findings: 0")

    def test_fails_a_repeating_step_when_the_round_limit_is_reached(self):
        relay = self.start({"id": "review", "command": PYTHON, "args": ["-c", COUNTING],
                            "env": {"WF_COUNT": self.path("rounds-fail")}})
        workflow = run(relay, {"steps": [
            {"id": "check", "agentId": "review", "input": "review",
             "repeat": {"max": 1, "untilOutputMatches": r"findings: 0"}},
        ]})
        self.assertEqual(workflow["status"], "failed")
        finished = steps_of(workflow)
        self.assertEqual(finished["check"]["status"], "failed")
        self.assertEqual(finished["check"]["error"], "repeat_limit_reached")
        self.assertEqual(finished["check"]["attempts"], 1)

    # ------------------------------------------------------------ fail on own report

    def test_fails_a_step_whose_output_matches_the_fail_pattern_and_skips_its_dependents(self):
        relay = self.start(echo())
        workflow = run(relay, {"steps": [
            {"id": "fix", "agentId": "echo", "input": "BLOCKED: tests need a socket",
             "failIfOutputMatches": "^BLOCKED"},
            {"id": "ship", "agentId": "echo", "needs": ["fix"], "input": "ship it"},
        ]})
        self.assertEqual(workflow["status"], "failed")
        finished = steps_of(workflow)
        self.assertEqual(finished["fix"]["status"], "failed")
        self.assertEqual(finished["fix"]["error"], "output_matched_fail_pattern")
        self.assertEqual(finished["fix"]["output"], "BLOCKED: tests need a socket")
        self.assertEqual(finished["ship"]["status"], "skipped")
        self.assertEqual(finished["ship"]["error"], "dependency_not_completed")
        self.assertEqual(finished["ship"]["taskIds"], [])

    def test_completes_a_step_whose_output_does_not_match_the_fail_pattern(self):
        relay = self.start(echo())
        workflow = run(relay, {"steps": [
            {"id": "fix", "agentId": "echo", "input": "DONE: fixed",
             "failIfOutputMatches": "^BLOCKED"},
        ]})
        self.assertEqual(workflow["status"], "completed")
        self.assertEqual(steps_of(workflow)["fix"]["status"], "completed")

    def test_one_foreach_item_matching_the_fail_pattern_fails_the_step_and_skips_its_dependent(self):
        relay = self.start(echo())
        workflow = run(relay, {"steps": [
            {"id": "fan", "agentId": "echo", "foreach": ["BLOCKED: x", "ok"],
             "input": "{{item}}", "failIfOutputMatches": "^BLOCKED"},
            {"id": "collect", "agentId": "echo", "needs": ["fan"], "input": "collect it"},
        ]})
        self.assertEqual(workflow["status"], "failed")
        finished = steps_of(workflow)
        self.assertEqual(finished["fan"]["status"], "failed")
        self.assertEqual(finished["fan"]["error"], "output_matched_fail_pattern")
        self.assertEqual(json.loads(finished["fan"]["output"]), ["BLOCKED: x", "ok"])
        self.assertEqual(finished["collect"]["status"], "skipped")
        self.assertEqual(finished["collect"]["error"], "dependency_not_completed")
        self.assertEqual(finished["collect"]["taskIds"], [])

    def test_the_fail_pattern_is_tested_against_each_item_and_never_against_the_array(self):
        # The aggregate is a JSON array, so an anchored bracket pattern must not fail a
        # fan-out whose serialization merely starts with "[", while the same pattern still
        # fails when an actual item begins with one.
        relay = self.start(echo())
        plain = run(relay, {"steps": [
            {"id": "fan", "agentId": "echo", "foreach": ["plain", "text"],
             "input": "{{item}}", "failIfOutputMatches": r"^\["},
        ]})
        self.assertEqual(plain["status"], "completed")
        self.assertEqual(steps_of(plain)["fan"]["status"], "completed")

        bracketed = run(relay, {"steps": [
            {"id": "fan", "agentId": "echo", "foreach": ["[bad", "fine"],
             "input": "{{item}}", "failIfOutputMatches": r"^\["},
        ]})
        self.assertEqual(bracketed["status"], "failed")
        self.assertEqual(steps_of(bracketed)["fan"]["status"], "failed")
        self.assertEqual(steps_of(bracketed)["fan"]["error"], "output_matched_fail_pattern")

    def test_a_foreach_step_with_no_matching_item_still_feeds_json_array_output_to_its_dependent(self):
        """Guard: a nonmatching foreach step completes with its array in item order."""
        relay = self.start(echo())
        workflow = run(relay, {"steps": [
            {"id": "fan", "agentId": "echo", "foreach": ["two", "one"],
             "input": "{{item}}", "failIfOutputMatches": "^BLOCKED"},
            {"id": "collect", "agentId": "echo", "needs": ["fan"],
             "input": "collected={{fan.output}}"},
        ]})
        self.assertEqual(workflow["status"], "completed")
        finished = steps_of(workflow)
        self.assertEqual(finished["fan"]["status"], "completed")
        self.assertEqual(json.loads(finished["fan"]["output"]), ["two", "one"])
        self.assertEqual(len(finished["fan"]["taskIds"]), 2)
        self.assertEqual(finished["collect"]["status"], "completed")
        self.assertEqual(finished["collect"]["output"], 'collected=["two", "one"]')

    # ------------------------------------------------------------------- needsPolicy

    def test_a_needs_policy_any_fan_in_runs_when_one_branch_times_out(self):
        # One of two parallel builds hits its timeout while the other finishes; the review
        # step with needsPolicy any still runs, reading the finished build and a marker for
        # the failed one instead of being skipped with the whole run.
        relay = self.start([
            echo(),
            {"id": "slow", "command": PYTHON, "args": ["-c", SLOW]},
        ])
        workflow = run(relay, {"steps": [
            {"id": "fast-build", "agentId": "echo", "input": "build-ok"},
            {"id": "slow-build", "agentId": "slow", "input": "never finishes",
             "timeoutMs": 300},
            {"id": "review", "agentId": "echo", "needs": ["fast-build", "slow-build"],
             "needsPolicy": "any", "input":
             "review {{fast-build.output}} against {{slow-build.output}}"},
        ]})
        # The run still reports failed because one branch timed out; the point is that the
        # review step itself runs instead of being skipped along with it.
        self.assertEqual(workflow["status"], "failed")
        self.assertIn("step slow-build failed", workflow["error"])
        finished = steps_of(workflow)
        self.assertEqual(finished["review"]["status"], "completed")
        self.assertIn("review build-ok against [slow-build did not complete:",
                      finished["review"]["output"])
        self.assertIn("status=failed", finished["review"]["output"])
        self.assertEqual(finished["fast-build"]["needsPolicy"], None)
        self.assertEqual(finished["review"]["needsPolicy"], "any")

    def test_any_fan_in_and_all_child_render_unfinished_and_failed_ancestors_distinctly(self):
        release = self.path("release-running-ancestor")
        hold = ("import os, pathlib, time\n"
                "while not pathlib.Path(os.environ['WF_RELEASE']).exists(): time.sleep(0.01)\n"
                "print('late output')\n")
        relay = self.start([echo(), {"id": "hold", "command": PYTHON,
                                    "args": ["-c", hold], "env": {"WF_RELEASE": release}}])
        status, submitted = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "slow", "agentId": "hold", "input": "wait for release"},
            {"id": "bad", "agentId": "echo", "input": "BLOCKED", "failIfOutputMatches": "^BLOCKED"},
            {"id": "skip", "agentId": "echo", "needs": ["bad", "slow"], "input": "never run"},
            {"id": "good", "agentId": "echo", "input": "ok"},
            {"id": "pick", "agentId": "echo", "needs": ["skip", "good"], "needsPolicy": "any",
             "input": "slow=<{{slow.output}}> bad=<{{bad.output}}> skip=<{{skip.output}}>"},
            {"id": "final", "agentId": "echo", "needs": ["pick"], "needsPolicy": "all",
             "input": "bad=<{{bad.output}}> skip=<{{skip.output}}> parent=<{{pick.output}}>"},
        ]})
        self.assertEqual(status, 202, submitted)
        try:
            deadline = time.time() + 10
            while time.time() < deadline:
                status, view = relay.request("GET", f"/v1/workflows/{submitted['id']}")
                self.assertEqual(status, 200)
                steps = steps_of(view)
                if steps["final"]["status"] == "completed" or view["status"] in TERMINAL:
                    break
                time.sleep(0.02)
            self.assertEqual(steps["final"]["status"], "completed", view)
            self.assertEqual(steps["slow"]["status"], "running")
            expected = ("slow=<> bad=<[bad did not complete: status=failed "
                        "error=output_matched_fail_pattern]> skip=<[skip did not complete: "
                        "status=skipped error=dependency_not_completed]>")
            self.assertEqual(steps["pick"]["output"], expected)
            self.assertEqual(steps["final"]["output"], f"bad=<> skip=<> parent=<{expected}>")
            self.assertEqual(steps["slow"]["needsPolicy"], None)
            self.assertEqual(steps["pick"]["needsPolicy"], "any")
            self.assertEqual(steps["final"]["needsPolicy"], "all")
        finally:
            with open(release, "w", encoding="utf-8") as handle:
                handle.write("finish")
        self.assertEqual(wait(relay, submitted["id"])["status"], "failed")

    def test_any_fan_in_marks_a_cancelled_child_task_and_all_child_keeps_it_empty(self):
        relay = self.start([echo(), {"id": "hold", "command": PYTHON, "args": ["-c", SLOW]}])
        status, submitted = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "held", "agentId": "hold", "input": "cancel my child"},
            {"id": "good", "agentId": "echo", "input": "kept"},
            {"id": "pick", "agentId": "echo", "needs": ["held", "good"], "needsPolicy": "any",
             "input": "{{good.output}} / {{held.output}}"},
            {"id": "final", "agentId": "echo", "needs": ["pick"], "needsPolicy": "all",
             "input": "cancelled=<{{held.output}}>"},
        ]})
        self.assertEqual(status, 202, submitted)
        deadline = time.time() + 10
        task = {}
        while time.time() < deadline:
            status, view = relay.request("GET", f"/v1/workflows/{submitted['id']}")
            self.assertEqual(status, 200)
            held = steps_of(view)["held"]
            if held["taskIds"]:
                status, task = relay.request("GET", f"/v1/tasks/{held['taskIds'][0]}")
                self.assertEqual(status, 200)
                if task["status"] == "running":
                    break
            time.sleep(0.02)
        self.assertEqual(task.get("status"), "running", view)
        status, cancelled = relay.request("DELETE", f"/v1/tasks/{held['taskIds'][0]}")
        self.assertEqual(status, 200)
        self.assertEqual(cancelled["status"], "cancelled")
        done = wait(relay, submitted["id"])
        self.assertEqual(done["status"], "cancelled")
        steps = steps_of(done)
        self.assertEqual(steps["held"]["status"], "cancelled")
        self.assertEqual(steps["held"]["error"], "task_cancelled")
        self.assertEqual(steps["pick"]["status"], "completed")
        self.assertEqual(steps["pick"]["output"],
                         "kept / [held did not complete: status=cancelled error=task_cancelled]")
        self.assertEqual(steps["final"]["status"], "completed")
        self.assertEqual(steps["final"]["output"], "cancelled=<>")

    def test_a_needs_policy_any_step_is_skipped_when_no_need_completed(self):
        relay = self.start({"id": "failer", "command": PYTHON, "args": ["-c", EXIT_ON_FAIL]})
        workflow = run(relay, {"steps": [
            {"id": "first", "agentId": "failer", "input": "FAIL: gone"},
            {"id": "second", "agentId": "failer", "input": "FAIL: also gone"},
            {"id": "pick", "agentId": "failer", "needs": ["first", "second"],
             "needsPolicy": "any", "input": "pick from {{first.output}}"},
        ]})
        self.assertEqual(workflow["status"], "failed")
        finished = steps_of(workflow)
        self.assertEqual(finished["first"]["status"], "failed")
        self.assertEqual(finished["pick"]["status"], "skipped")
        self.assertEqual(finished["pick"]["error"], "dependency_not_completed")
        self.assertEqual(finished["pick"]["taskIds"], [])

    # ------------------------------------------------------------------- control

    def test_cancel_stops_the_run_and_its_running_children(self):
        relay = self.start({"id": "slow", "command": PYTHON, "args": ["-c", SLOW]})
        _, submitted = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "wait", "agentId": "slow", "input": "sleep"},
        ]})
        workflow_id = submitted["id"]
        deadline = time.time() + 10
        view = {}
        while time.time() < deadline:
            _, view = relay.request("GET", f"/v1/workflows/{workflow_id}")
            if view["steps"][0]["status"] == "running":
                break
            time.sleep(0.02)
        self.assertEqual(view["steps"][0]["status"], "running")

        status, cancelled = relay.request("DELETE", f"/v1/workflows/{workflow_id}")
        self.assertEqual(status, 200)
        self.assertEqual(cancelled["status"], "cancelled")
        self.assertEqual(cancelled["steps"][0]["status"], "cancelled")

        _, tasks = relay.request("GET", "/v1/tasks")
        self.assertEqual(len(tasks["tasks"]), 1)
        self.assertEqual(tasks["tasks"][0]["status"], "cancelled")

        # A second cancel is a no-op rather than an error.
        status, again = relay.request("DELETE", f"/v1/workflows/{workflow_id}")
        self.assertEqual(status, 200)
        self.assertEqual(again["status"], "cancelled")

    def test_resume_skips_the_steps_that_already_completed(self):
        mark = self.path("resume-mark")
        agents = [
            echo(),
            {"id": "flaky", "command": PYTHON, "args": ["-c", FLAKY],
             "env": {"WF_MARK": mark}},
        ]
        relay = self.start(agents)
        _, submitted = relay.request("POST", "/v1/workflows", {"name": "resume", "steps": [
            {"id": "first", "agentId": "echo", "input": "kept"},
            {"id": "second", "agentId": "flaky", "needs": ["first"], "input": "retry me"},
        ]})
        workflow_id = submitted["id"]
        failed = wait(relay, workflow_id)
        self.assertEqual(failed["status"], "failed")
        kept = steps_of(failed)["first"]
        self.assertEqual(kept["output"], "kept")
        # The step that the resume will skip must already carry its window, so the journal
        # has something to keep.
        self.assertIsNotNone(kept["startedAt"])
        self.assertIsNotNone(kept["finishedAt"])
        self.assertLessEqual(kept["startedAt"], kept["finishedAt"])
        self.assertEqual(len(kept["attemptTimes"]), kept["attempts"])
        self.stop(relay)

        # Restart against the same state directory: the journal is all that survives.
        relay = self.start(agents)
        status, gone = relay.request("GET", f"/v1/workflows/{workflow_id}")
        self.assertEqual(status, 404)
        self.assertIn("resume", gone["message"])

        status, resumed = relay.request("POST", f"/v1/workflows/{workflow_id}/resume")
        self.assertEqual(status, 202)
        done = wait(relay, workflow_id)
        self.assertEqual(done["status"], "completed")
        finished = steps_of(done)
        self.assertEqual(finished["first"]["status"], "completed")
        self.assertEqual(finished["first"]["output"], "kept")
        self.assertEqual(finished["first"]["attempts"], 1)
        self.assertEqual(finished["first"]["taskIds"], [])
        self.assertEqual(finished["first"]["startedAt"], kept["startedAt"])
        self.assertEqual(finished["first"]["finishedAt"], kept["finishedAt"])
        self.assertEqual(finished["first"]["attemptTimes"], kept["attemptTimes"])
        self.assertEqual(finished["second"]["output"], "recovered")

    def test_resume_publishes_nothing_the_journal_already_completed(self):
        relay = self.start(echo())
        status, submitted = relay.request("POST", "/v1/workflows", {"name": "replay", "steps": [
            {"id": "first", "agentId": "echo", "input": "kept"},
            {"id": "second", "agentId": "echo", "needs": ["first"], "input": "also kept"},
        ]})
        self.assertEqual(status, 202)
        workflow_id, session_id = submitted["id"], submitted["sessionId"]
        self.assertEqual(wait(relay, workflow_id)["status"], "completed")
        before = feed(relay, session_id)
        self.assertIn(("first", "completed"),
                      [(event["stepId"], event["newStatus"]) for event in before])
        cursor = before[-1]["seq"]

        status, _ = relay.request("POST", f"/v1/workflows/{workflow_id}/resume")
        self.assertEqual(status, 202)
        done = wait(relay, workflow_id)
        self.assertEqual(done["status"], "completed")
        self.assertEqual(done["steps"][0]["output"], "kept")

        # A resume repeats no work on a run that already finished, so the feed continues
        # from the same seq with nothing new: the restored steps and the run status are
        # stamped with what the feed already published.
        self.assertEqual(feed(relay, session_id, cursor), [])

    def test_a_resumed_run_still_publishes_the_step_it_runs_afterwards(self):
        mark = self.path("resume-feed-mark")
        agents = [
            echo(),
            {"id": "flaky", "command": PYTHON, "args": ["-c", FLAKY],
             "env": {"WF_MARK": mark}},
        ]
        relay = self.start(agents)
        _, submitted = relay.request("POST", "/v1/workflows", {"name": "resume-feed", "steps": [
            {"id": "kept", "agentId": "echo", "input": "kept"},
            {"id": "retry", "agentId": "flaky", "needs": ["kept"], "input": "retry me"},
        ]})
        workflow_id, session_id = submitted["id"], submitted["sessionId"]
        self.assertEqual(wait(relay, workflow_id)["status"], "failed")
        before = feed(relay, session_id)
        self.assertIn(("kept", "completed"),
                      [(event["stepId"], event["newStatus"]) for event in before])
        cursor = before[-1]["seq"]

        status, _ = relay.request("POST", f"/v1/workflows/{workflow_id}/resume")
        self.assertEqual(status, 202)
        self.assertEqual(wait(relay, workflow_id)["status"], "completed")

        after = feed(relay, session_id, cursor)
        # The step the journal already completed publishes nothing a second time...
        self.assertNotIn("kept", [event["stepId"] for event in after])
        # ...while the step the resume actually ran reports its completion past the cursor.
        completed = [event for event in after
                     if event["stepId"] == "retry" and event["newStatus"] == "completed"]
        self.assertEqual(len(completed), 1, after)
        self.assertGreater(completed[0]["seq"], cursor)

    def test_a_resumed_step_refused_at_submission_still_reports_its_failure(self):
        mark = self.path("resume-refused-mark")
        agents = [
            echo(),
            {"id": "flaky", "command": PYTHON, "args": ["-c", FLAKY],
             "env": {"WF_MARK": mark}},
        ]
        relay = self.start(agents)
        _, submitted = relay.request("POST", "/v1/workflows", {"name": "resume-refused", "steps": [
            {"id": "kept", "agentId": "echo", "input": "kept"},
            {"id": "retry", "agentId": "flaky", "needs": ["kept"], "input": "retry me"},
        ]})
        workflow_id, session_id = submitted["id"], submitted["sessionId"]
        self.assertEqual(wait(relay, workflow_id)["status"], "failed")
        before = feed(relay, session_id)
        cursor = before[-1]["seq"]

        # Drop the retried step's agent, so the resumed attempt fails in _launch before it
        # ever reaches running; resume does not re-validate the journal against the registry.
        relay.write_registry(echo())
        status, reloaded = relay.reload()
        self.assertEqual(status, 200, reloaded)

        status, _ = relay.request("POST", f"/v1/workflows/{workflow_id}/resume")
        self.assertEqual(status, 202)
        self.assertEqual(wait(relay, workflow_id)["status"], "failed")

        # The resume did not replay the kept step, but the attempt it made must reach the
        # feed: a seeded baseline would hide a failure that never passed through running.
        after = feed(relay, session_id, cursor)
        self.assertEqual(
            [(event["stepId"], event["oldStatus"], event["newStatus"]) for event in after],
            [(None, "queued", "failed"), ("retry", "pending", "failed")])

    def test_a_resume_after_a_restart_republishes_no_journaled_completion(self):
        mark = self.path("resume-restart-feed-mark")
        agents = [
            echo(),
            {"id": "flaky", "command": PYTHON, "args": ["-c", FLAKY],
             "env": {"WF_MARK": mark}},
        ]
        relay = self.start(agents)
        _, submitted = relay.request("POST", "/v1/workflows", {"name": "resume-restart", "steps": [
            {"id": "kept", "agentId": "echo", "input": "kept"},
            {"id": "retry", "agentId": "flaky", "needs": ["kept"], "input": "retry me"},
        ]})
        workflow_id, session_id = submitted["id"], submitted["sessionId"]
        self.assertEqual(wait(relay, workflow_id)["status"], "failed")
        self.stop(relay)

        # The feed lives in memory, so the journal is the only state the resume can read.
        relay = self.start(agents)
        self.assertEqual(feed(relay, session_id), [])
        status, _ = relay.request("POST", f"/v1/workflows/{workflow_id}/resume")
        self.assertEqual(status, 202)
        self.assertEqual(wait(relay, workflow_id)["status"], "completed")

        after = feed(relay, session_id)
        self.assertNotIn("kept", [event["stepId"] for event in after])
        self.assertIn(("retry", "completed"),
                      [(event["stepId"], event["newStatus"]) for event in after])

    def test_resume_reads_a_journal_without_fail_patterns_or_needs_policy(self):
        mark = self.path("legacy-journal-mark")
        agents = [
            echo(),
            {"id": "flaky", "command": PYTHON, "args": ["-c", FLAKY],
             "env": {"WF_MARK": mark}},
        ]
        relay = self.start(agents)
        _, submitted = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "first", "agentId": "echo", "input": "kept"},
            {"id": "second", "agentId": "flaky", "needs": ["first"], "input": "retry me"},
        ]})
        workflow_id = submitted["id"]
        self.assertEqual(wait(relay, workflow_id)["status"], "failed")
        self.stop(relay)

        # Rewrite the journal as a version predating both optional fields wrote it.
        journal = os.path.join(self.state, "workflows", f"{workflow_id}.jsonl")
        with open(journal, encoding="utf-8") as handle:
            records = [json.loads(line) for line in handle if line.strip()]
        for record in records:
            for step in record.get("spec", {}).get("steps", []):
                step.pop("failIfOutputMatches", None)
                step.pop("needsPolicy", None)
        with open(journal, "w", encoding="utf-8") as handle:
            for record in records:
                handle.write(json.dumps(record) + "\n")

        relay = self.start(agents)
        status, _ = relay.request("POST", f"/v1/workflows/{workflow_id}/resume")
        self.assertEqual(status, 202)
        done = wait(relay, workflow_id)
        self.assertEqual(done["status"], "completed")
        self.assertEqual(steps_of(done)["second"]["output"], "recovered")

    def test_a_resumed_run_keeps_its_request_id(self):
        mark = self.path("resume-request-mark")
        relay = self.start({"id": "flaky", "command": PYTHON, "args": ["-c", FLAKY],
                            "env": {"WF_MARK": mark}})
        spec = {"name": "resume-id", "requestId": "resume-1",
                "steps": [{"id": "only", "agentId": "flaky", "input": "go"}]}
        status, submitted = relay.request("POST", "/v1/workflows", spec)
        self.assertEqual(status, 202)
        self.assertEqual(wait(relay, submitted["id"])["status"], "failed")

        status, _ = relay.request("POST", f"/v1/workflows/{submitted['id']}/resume")
        self.assertEqual(status, 202)
        # Replaying the original submission must find the resumed run, not the dead one.
        status, again = relay.request("POST", "/v1/workflows", spec)
        self.assertEqual(status, 200)
        self.assertEqual(again["id"], submitted["id"])
        self.assertIn(again["status"], ("queued", "running", "completed"))

    def test_resume_reports_an_unknown_run(self):
        relay = self.start(echo())
        status, body = relay.request("POST", "/v1/workflows/wf-00000000000000000000000000000000/resume")
        self.assertEqual(status, 404)
        self.assertEqual(body["error"], "unknown_workflow")

    def test_a_document_less_route_drops_the_body_shape_and_still_acts(self):
        # Resume and the kill button take no document: their body is read only to keep the
        # connection in sync, so any valid JSON is accepted and the route still does its work.
        mark = self.path("document-less-mark")
        relay = self.start([
            echo(),
            {"id": "flaky", "command": PYTHON, "args": ["-c", FLAKY],
             "env": {"WF_MARK": mark}},
            {"id": "slow", "command": PYTHON, "args": ["-c", SLOW]},
        ])
        _, submitted = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "only", "agentId": "flaky", "input": "retry me"}]})
        self.assertEqual(wait(relay, submitted["id"])["status"], "failed")
        status, _ = relay.request("POST", f"/v1/workflows/{submitted['id']}/resume", "[]")
        self.assertEqual(status, 202)
        self.assertEqual(wait(relay, submitted["id"])["status"], "completed")

        _, running = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "only", "agentId": "slow", "input": "long job"}]})
        deadline = time.time() + 10
        view = {}
        while time.time() < deadline:
            _, view = relay.request("GET", f"/v1/workflows/{running['id']}")
            if view["steps"][0]["status"] == "running":
                break
            time.sleep(0.02)
        self.assertEqual(view["steps"][0]["status"], "running")
        status, killed = relay.request("POST", "/v1/pressure/kill", '"x"')
        self.assertEqual(status, 200)
        self.assertIn(running["id"], killed["killed"])

        # A route that does read the document still refuses a body that is not an object.
        for body in ("[]", '"x"'):
            status, refused = relay.request("POST", "/v1/workflows", body)
            self.assertEqual(status, 400, body)
            self.assertEqual(refused["error"], "invalid_request")

    def test_resume_takes_the_same_room_rule_as_a_submission(self):
        # A journal outlives the run it belongs to, so resuming an evicted id is the one path
        # that could re-add runs forever: the store's bound must hold here too.
        first_release = self.path("release-first")
        second_release = self.path("release-second")
        hold = ("import os, pathlib, time\n"
                "while not pathlib.Path(os.environ['WF_RELEASE']).exists(): time.sleep(0.01)\n"
                "print('released')\n")
        relay = self.start(
            [echo(),
             {"id": "hold-a", "command": PYTHON, "args": ["-c", hold],
              "env": {"WF_RELEASE": first_release}},
             {"id": "hold-b", "command": PYTHON, "args": ["-c", hold],
              "env": {"WF_RELEASE": second_release}}],
            env={"AGENT_RELAY_MAX_WORKFLOWS": "2"})
        self.assertEqual(relay.request("GET", "/healthz")[1]["limits"]["maxWorkflows"], 2)

        status, held = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "only", "agentId": "hold-a", "input": "hold the first slot"}]})
        self.assertEqual(status, 202, held)
        # Fills the second slot, then gets evicted by the next submission: only its journal
        # survives, which is exactly what a resume reads.
        gone = run(relay, {"steps": [{"id": "only", "agentId": "echo", "input": "evictable"}]})
        run(relay, {"steps": [{"id": "only", "agentId": "echo", "input": "replaces it"}]})
        self.assertEqual(relay.request("GET", f"/v1/workflows/{gone['id']}")[0], 404)
        status, held_again = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "only", "agentId": "hold-b", "input": "hold the other slot"}]})
        self.assertEqual(status, 202, held_again)
        # Both stored runs are unfinished now, so nothing is evictable.
        _, full = relay.request("GET", "/v1/workflows?limit=10")
        self.assertEqual({wf["id"] for wf in full["workflows"]},
                         {held["id"], held_again["id"]})

        status, refused = relay.request("POST", f"/v1/workflows/{gone['id']}/resume")
        self.assertEqual((status, refused["error"]), (503, "workflow_capacity_reached"))
        # The refusal starts no run: the id stays out of the store and the bound holds.
        self.assertEqual(relay.request("GET", f"/v1/workflows/{gone['id']}")[0], 404)
        _, still_full = relay.request("GET", "/v1/workflows?limit=10")
        self.assertEqual({wf["id"] for wf in still_full["workflows"]},
                         {held["id"], held_again["id"]})

        # With one finished run in the store, a resume evicts it by the submission rule.
        with open(first_release, "w", encoding="utf-8") as handle:
            handle.write("go")
        self.assertEqual(wait(relay, held["id"])["status"], "completed")
        # The evicted run is journal-only, so resume has no previous object to continue: it
        # must still publish its run-level movement to completion, or the feed would silently
        # miss a run it restarted. A live previous run suppresses that event instead.
        cursor = feed(relay, gone["sessionId"])[-1]["seq"]
        status, resumed = relay.request("POST", f"/v1/workflows/{gone['id']}/resume")
        self.assertEqual(status, 202, resumed)
        self.assertEqual(wait(relay, gone["id"])["status"], "completed")
        self.assertIn((None, "queued", "completed"),
                      [(event["stepId"], event["oldStatus"], event["newStatus"])
                       for event in feed(relay, gone["sessionId"], cursor)])
        self.assertEqual(relay.request("GET", f"/v1/workflows/{held['id']}")[0], 404)
        self.assertEqual(relay.request("GET", f"/v1/workflows/{held_again['id']}")[0], 200)
        _, bounded = relay.request("GET", "/v1/workflows?limit=10")
        self.assertEqual({wf["id"] for wf in bounded["workflows"]},
                         {gone["id"], held_again["id"]})
        with open(second_release, "w", encoding="utf-8") as handle:
            handle.write("go")

    def test_resume_of_a_stored_finished_run_evicts_nothing(self):
        relay = self.start(echo(), env={"AGENT_RELAY_MAX_WORKFLOWS": "2"})
        first = run(relay, {"requestId": "keep-a",
                            "steps": [{"id": "only", "agentId": "echo", "input": "A"}]})
        second = run(relay, {"requestId": "keep-b",
                             "steps": [{"id": "only", "agentId": "echo", "input": "B"}]})
        # Both are stored and finished, so the store is at the bound and the resumed id is
        # already there: the resume replaces its own entry instead of needing a new one.
        self.assertEqual(relay.request("GET", "/v1/workflows?limit=10")[1]["workflows"][0]["id"],
                         second["id"])
        status, resumed = relay.request("POST", f"/v1/workflows/{second['id']}/resume")
        self.assertEqual(status, 202, resumed)
        self.assertEqual(wait(relay, second["id"])["status"], "completed")
        # Nothing was evicted: A stays stored with its requestId, so a replay returns it
        # rather than starting a second run.
        self.assertEqual(relay.request("GET", f"/v1/workflows/{first['id']}")[0], 200)
        status, replay = relay.request("POST", "/v1/workflows", {
            "requestId": "keep-a",
            "steps": [{"id": "only", "agentId": "echo", "input": "A"}]})
        self.assertEqual(status, 200)
        self.assertEqual(replay["id"], first["id"])
        _, listing = relay.request("GET", "/v1/workflows?limit=10")
        self.assertEqual({wf["id"] for wf in listing["workflows"]},
                         {first["id"], second["id"]})

    # ------------------------------------------------------------------ idempotency

    def test_returns_the_same_run_for_a_reused_request_id(self):
        relay = self.start(echo())
        spec = {"name": "idem", "requestId": "run-1",
                "steps": [{"id": "only", "agentId": "echo", "input": "once"}]}
        status, first = relay.request("POST", "/v1/workflows", spec)
        self.assertEqual(status, 202)
        status, again = relay.request("POST", "/v1/workflows", spec)
        self.assertEqual(status, 200)
        self.assertEqual(again["id"], first["id"])

        conflict = dict(spec, name="different")
        status, body = relay.request("POST", "/v1/workflows", conflict)
        self.assertEqual(status, 409)
        self.assertEqual(body["error"], "idempotency_conflict")

    # ------------------------------------------------------------------ validation

    def test_rejects_malformed_workflows_with_a_specific_error(self):
        base = {"id": "a", "agentId": "echo", "input": "x"}
        cases = [
            ("empty_steps", {"steps": []}, "invalid_steps"),
            ("unknown_workflow_field", {"bogus": 1, "steps": [base]}, "unknown_field"),
            ("unknown_step_field", {"steps": [{**base, "nope": 1}]}, "unknown_field"),
            ("missing_input", {"steps": [{"id": "a", "agentId": "echo"}]}, "input_required"),
            ("duplicate_step", {"steps": [base, dict(base)]}, "duplicate_step"),
            ("unknown_agent", {"steps": [{"id": "a", "agentId": "ghost", "input": "x"}]},
             "unknown_agent"),
            ("unknown_need", {"steps": [{**base, "needs": ["zzz"]}]}, "unknown_step"),
            ("self_need", {"steps": [{**base, "needs": ["a"]}]}, "cyclic_dependency"),
            ("cycle", {"steps": [{**base, "needs": ["b"]},
                                 {"id": "b", "agentId": "echo", "input": "y",
                                  "needs": ["a"]}]}, "cyclic_dependency"),
            ("reference_to_nothing", {"steps": [{**base, "input": "{{ghost.output}}"}]},
             "unknown_reference"),
            ("reference_without_a_dependency",
             {"steps": [base, {"id": "b", "agentId": "echo", "input": "{{a.output}}"}]},
             "unknown_reference"),
            ("item_without_foreach", {"steps": [{**base, "input": "{{item}}"}]},
             "unknown_reference"),
            ("malformed_placeholder", {"steps": [{**base, "input": "{{a.output"}]},
             "invalid_template"),
            ("foreach_too_wide",
             {"steps": [{"id": "a", "agentId": "echo", "input": "x",
                         "foreach": [str(i) for i in range(64)]}]}, "invalid_foreach"),
            ("repeat_with_foreach",
             {"steps": [{**base, "foreach": ["x"],
                         "repeat": {"max": 2, "untilOutputMatches": "done"}}]},
             "invalid_repeat"),
            ("repeat_bad_regex",
             {"steps": [{**base, "repeat": {"max": 2, "untilOutputMatches": "("}}]},
             "invalid_repeat"),
            ("fail_if_bad_regex", {"steps": [{**base, "failIfOutputMatches": "("}]},
             "invalid_fail_if"),
            ("fail_if_empty", {"steps": [{**base, "failIfOutputMatches": ""}]},
             "invalid_fail_if"),
            ("fail_if_not_a_string", {"steps": [{**base, "failIfOutputMatches": 5}]},
             "invalid_fail_if"),
            ("zero_timeout", {"steps": [{**base, "timeoutMs": 0}]}, "invalid_timeout"),
            ("bad_needs_policy", {"steps": [{**base, "needsPolicy": "some"}]},
             "invalid_needs_policy"),
            ("needs_policy_not_a_string", {"steps": [{**base, "needsPolicy": 1}]},
             "invalid_needs_policy"),
            ("needs_policy_without_needs", {"steps": [{**base, "needsPolicy": "any"}]},
             "invalid_needs_policy"),
            ("bad_cwd", {"steps": [{**base, "cwd": ""}]}, "invalid_cwd"),
            ("too_many_retries", {"steps": [{**base, "retries": 99}]}, "invalid_retries"),
            ("bad_options", {"steps": [{**base, "options": ["effort"]}]}, "invalid_options"),
            ("bad_option_value", {"steps": [{**base, "options": {"effort": 1}}]},
             "invalid_options"),
            ("non_boolean_read_only", {"steps": [{**base, "readOnly": "yes"}]},
             "invalid_read_only"),
        ]
        relay = self.start(echo())
        for name, spec, expected in cases:
            with self.subTest(name):
                status, body = relay.request("POST", "/v1/workflows", spec)
                self.assertEqual(status, 400, body)
                self.assertEqual(body["error"], expected)

        _, listing = relay.request("GET", "/v1/workflows")
        self.assertEqual(listing["workflows"], [])

    def test_refuses_an_unencodable_step_field_with_400_and_creates_no_run(self):
        relay = self.start(echo())
        # The escape is sent verbatim: a lone surrogate is not UTF-8, so only the escape keeps
        # this test's own body valid.
        status, body = relay.request(
            "POST", "/v1/workflows",
            '{"steps": [{"id": "a", "agentId": "echo", "input": "\\ud800"}]}')
        self.assertEqual(status, 400, body)
        self.assertEqual(body["error"], "invalid_input")
        self.assertIn("steps[0].input", body["message"])
        # A foreach item is spliced into the task input verbatim, so it needs the same check.
        status, body = relay.request(
            "POST", "/v1/workflows",
            '{"steps": [{"id": "a", "agentId": "echo", "input": "{{item}}",'
            ' "foreach": ["ok", "\\ud800"]}]}')
        self.assertEqual(status, 400, body)
        self.assertEqual(body["error"], "invalid_foreach")
        self.assertIn("steps[0].foreach", body["message"])
        for cwd in ('"/tmp/a\\u0000b"', '"/tmp/\\ud800"'):
            status, body = relay.request(
                "POST", "/v1/workflows",
                '{"steps": [{"id": "a", "agentId": "echo", "input": "x", "cwd": %s}]}' % cwd)
            self.assertEqual(status, 400, body)
            self.assertEqual(body["error"], "invalid_cwd")
            self.assertIn("steps[0].cwd", body["message"])
        _, listing = relay.request("GET", "/v1/workflows")
        self.assertEqual(listing["workflows"], [])

        # The same document with encodable text still starts a run.
        status, submitted = relay.request(
            "POST", "/v1/workflows",
            {"steps": [{"id": "a", "agentId": "echo", "input": "ok"}]})
        self.assertEqual(status, 202, submitted)

    def test_reports_an_unknown_workflow_and_lists_runs(self):
        relay = self.start(echo())
        status, body = relay.request("GET", "/v1/workflows/wf-deadbeef000000000000000000000000")
        self.assertEqual(status, 404)
        self.assertEqual(body["error"], "unknown_workflow")

        run(relay, {"name": "listed", "steps": [dict(id="a", agentId="echo", input="x")]})
        _, listing = relay.request("GET", "/v1/workflows?limit=10")
        self.assertEqual(len(listing["workflows"]), 1)
        self.assertNotIn("output", listing["workflows"][0]["steps"][0])

        _, filtered = relay.request("GET", "/v1/workflows?status=completed")
        self.assertEqual(len(filtered["workflows"]), 1)
        _, empty = relay.request("GET", "/v1/workflows?status=failed")
        self.assertEqual(empty["workflows"], [])

        status, body = relay.request("GET", "/v1/workflows?status=whatever")
        self.assertEqual(status, 400)
        self.assertEqual(body["error"], "invalid_status")

    def test_a_replay_of_an_evicted_run_returns_it_and_starts_no_second_run(self):
        release = self.path("release-after-eviction")
        calls = self.path("once-calls")
        hold = ("import os, pathlib, time\n"
                "while not pathlib.Path(os.environ['WF_RELEASE']).exists(): time.sleep(0.01)\n"
                "print('released')\n")
        once = ("import os, pathlib\n"
                "with open(os.environ['WF_CALLS'], 'a', encoding='utf-8') as handle:\n"
                "    handle.write('call\\n')\n"
                "print('done')\n")
        relay = self.start([
            {"id": "once", "command": PYTHON, "args": ["-c", once], "env": {"WF_CALLS": calls}},
            {"id": "hold", "command": PYTHON, "args": ["-c", hold], "env": {"WF_RELEASE": release}},
        ], env={"AGENT_RELAY_MAX_WORKFLOWS": "2"})
        spec = {"requestId": "evicted-1",
                "steps": [{"id": "only", "agentId": "once", "input": "go"}]}
        status, first = relay.request("POST", "/v1/workflows", spec)
        self.assertEqual(status, 202)
        self.assertEqual(wait(relay, first["id"])["status"], "completed")
        status, _ = relay.request("POST", "/v1/workflows", {
            "steps": [{"id": "slow", "agentId": "hold", "input": "wait"}]})
        self.assertEqual(status, 202)
        try:
            # The store holds one finished and one held run, so this submission evicts the
            # finished one: its memory goes, its journal and requestId stay answerable.
            status, evictor = relay.request("POST", "/v1/workflows", {
                "steps": [{"id": "again", "agentId": "once", "input": "evict"}]})
            self.assertEqual(status, 202)
            self.assertEqual(wait(relay, evictor["id"])["status"], "completed")
            status, body = relay.request("GET", f"/v1/workflows/{first['id']}")
            self.assertEqual((status, body["error"]), (404, "unknown_workflow"))

            # Replaying the same document returns the evicted run, never a second run whose
            # steps would launch the agent's work again.
            status, again = relay.request("POST", "/v1/workflows", spec)
            self.assertEqual(status, 200, again)
            self.assertEqual(again["id"], first["id"])
            self.assertEqual(again["status"], "completed")

            def calls_made():
                try:
                    with open(calls, encoding="utf-8") as handle:
                        return len(handle.read().splitlines())
                except OSError:
                    return 0

            # The original run and the evicting run are the only work; a replay that created a
            # run would launch the agent a third time.
            deadline = time.time() + 2
            while time.time() < deadline and calls_made() < 2:
                time.sleep(0.02)
            time.sleep(0.3)
            self.assertEqual(calls_made(), 2)

            different = dict(spec, name="different")
            status, body = relay.request("POST", "/v1/workflows", different)
            self.assertEqual((status, body["error"]), (409, "idempotency_conflict"))
        finally:
            with open(release, "w", encoding="utf-8") as handle:
                handle.write("finish")

    def test_a_resumed_evicted_run_takes_its_request_id_back(self):
        release = self.path("release-after-resume")
        mark = self.path("resumed-after-eviction-mark")
        hold = ("import os, pathlib, time\n"
                "while not pathlib.Path(os.environ['WF_RELEASE']).exists(): time.sleep(0.01)\n"
                "print('released')\n")
        relay = self.start([
            {"id": "flaky", "command": PYTHON, "args": ["-c", FLAKY], "env": {"WF_MARK": mark}},
            {"id": "hold", "command": PYTHON, "args": ["-c", hold], "env": {"WF_RELEASE": release}},
            echo(),
        ], env={"AGENT_RELAY_MAX_WORKFLOWS": "2"})
        spec = {"requestId": "resume-evicted-1",
                "steps": [{"id": "only", "agentId": "flaky", "input": "go"}]}
        status, submitted = relay.request("POST", "/v1/workflows", spec)
        self.assertEqual(status, 202)
        self.assertEqual(wait(relay, submitted["id"])["status"], "failed")
        status, _ = relay.request("POST", "/v1/workflows", {
            "steps": [{"id": "slow", "agentId": "hold", "input": "wait"}]})
        self.assertEqual(status, 202)
        try:
            # The store is full (one failed, one held run), so this evicts the failed run and
            # remembers its requestId.
            status, evictor = relay.request("POST", "/v1/workflows", {
                "steps": [{"id": "a", "agentId": "echo", "input": "evict"}]})
            self.assertEqual(status, 202)
            status, body = relay.request("GET", f"/v1/workflows/{submitted['id']}")
            self.assertEqual((status, body["error"]), (404, "unknown_workflow"))

            # The evicting run must be terminal before the resume: the store has two slots and
            # resume's _make_room() can only evict a finished run, so a still-running evictor
            # would make the resume answer 503 workflow_capacity_reached.
            self.assertEqual(wait(relay, evictor["id"])["status"], "completed")
            status, _ = relay.request("POST", f"/v1/workflows/{submitted['id']}/resume")
            self.assertEqual(status, 202)
            self.assertEqual(wait(relay, submitted["id"])["status"], "completed")
            # The resume took the requestId back, so a replay answers this live run instead of
            # the remembered failed view.
            status, again = relay.request("POST", "/v1/workflows", spec)
            self.assertEqual(status, 200, again)
            self.assertEqual(again["id"], submitted["id"])
            self.assertEqual(again["status"], "completed")

            # Evict the resumed run again. Its requestId memory now digests the journaled
            # document that resume rebuilt the run from, so a replay of the original document
            # must still answer it rather than 409 idempotency_conflict and new work.
            status, second_evictor = relay.request("POST", "/v1/workflows", {
                "steps": [{"id": "b", "agentId": "echo", "input": "evict again"}]})
            self.assertEqual(status, 202, second_evictor)
            self.assertEqual(relay.request("GET", f"/v1/workflows/{submitted['id']}")[0], 404)
            self.assertEqual(wait(relay, second_evictor["id"])["status"], "completed")
            status, evicted_view = relay.request("POST", "/v1/workflows", spec)
            self.assertEqual(status, 200, evicted_view)
            self.assertEqual(evicted_view["id"], submitted["id"])
            self.assertEqual(evicted_view["status"], "completed")
        finally:
            with open(release, "w", encoding="utf-8") as handle:
                handle.write("finish")

    def test_a_resume_at_the_memory_bound_keeps_the_evicted_request_id(self):
        relay = self.start(echo(), env={"AGENT_RELAY_MAX_WORKFLOWS": "2"})

        def submit(request_id):
            return run(relay, {"requestId": request_id,
                                "steps": [{"id": "a", "agentId": "echo",
                                           "input": request_id}]})

        first = submit("bound-a")
        submit("bound-b")       # fills both store slots
        submit("bound-c")       # evicts the first run and remembers bound-a
        submit("bound-d")       # evicts the second run, so the memory is at its bound
        status, body = relay.request("GET", f"/v1/workflows/{first['id']}")
        self.assertEqual((status, body["error"]), (404, "unknown_workflow"))

        # The resume asks for room, which remembers one more evicted run: at the bound that
        # forgets the oldest remembered id, and the run being resumed is exactly that one.
        # It still has to take its requestId back, or a replay repeats its agent work.
        status, _ = relay.request("POST", f"/v1/workflows/{first['id']}/resume")
        self.assertEqual(status, 202)
        self.assertEqual(wait(relay, first["id"])["status"], "completed")
        status, again = relay.request("POST", "/v1/workflows", {
            "requestId": "bound-a",
            "steps": [{"id": "a", "agentId": "echo", "input": "bound-a"}]})
        self.assertEqual(status, 200, again)
        self.assertEqual(again["id"], first["id"])

    def test_evicting_a_run_whose_document_holds_a_lone_surrogate_never_500s(self):
        relay = self.start(echo(), env={"AGENT_RELAY_MAX_WORKFLOWS": "1"})
        # validate_spec checks name only for type and length, so a lone surrogate reaches the
        # run; eviction then fingerprints the document for the replay memory.
        spec = {"requestId": "surrogate-1", "name": "\ud800",
                "steps": [{"id": "a", "agentId": "echo", "input": "go"}]}
        status, first = relay.request("POST", "/v1/workflows", spec)
        self.assertEqual(status, 202, first)
        self.assertEqual(wait(relay, first["id"])["status"], "completed")
        # Filling the store evicts that run: the digest must escape the surrogate as text
        # rather than encode it, so the submission still creates its run.
        status, second = relay.request("POST", "/v1/workflows", {
            "steps": [{"id": "a", "agentId": "echo", "input": "next"}]})
        self.assertEqual(status, 202, second)
        self.assertEqual(wait(relay, second["id"])["status"], "completed")
        status, again = relay.request("POST", "/v1/workflows", spec)
        self.assertEqual(status, 200, again)
        self.assertEqual(again["id"], first["id"])
        self.assertEqual(again["name"], "\ud800")
        status, body = relay.request("POST", "/v1/workflows", dict(spec, name="plain"))
        self.assertEqual((status, body["error"]), (409, "idempotency_conflict"))

    def test_the_evicted_request_id_memory_is_bounded_by_the_store_limit(self):
        relay = self.start(echo(), env={"AGENT_RELAY_MAX_WORKFLOWS": "1"})

        def submit(request_id):
            status, body = relay.request("POST", "/v1/workflows", {
                "requestId": request_id,
                "steps": [{"id": "a", "agentId": "echo", "input": request_id}]})
            self.assertEqual(status, 202, body)
            return wait(relay, body["id"])

        first = submit("evicted-a")
        second = submit("evicted-b")    # evicts first and remembers its requestId
        submit("evicted-c")             # evicts second and forgets first
        # Within the bound a replay still answers the evicted run ...
        status, again = relay.request("POST", "/v1/workflows", {
            "requestId": "evicted-b",
            "steps": [{"id": "a", "agentId": "echo", "input": "evicted-b"}]})
        self.assertEqual((status, again["id"]), (200, second["id"]))
        # ... and one older than the bound is forgotten, so its replay starts new work.
        status, again = relay.request("POST", "/v1/workflows", {
            "requestId": "evicted-a",
            "steps": [{"id": "a", "agentId": "echo", "input": "evicted-a"}]})
        self.assertEqual(status, 202)
        self.assertNotEqual(again["id"], first["id"])

    def test_refuses_a_new_run_when_a_full_store_holds_no_finished_run(self):
        # The eviction above always has a terminal run to drop; the 503 needs the other full
        # store. A run held open by its agent, not by a sleep, makes "still unfinished" an
        # observed fact: the only way it can end is this test writing the release file.
        release = self.path("release-capacity-run")
        hold = ("import os, pathlib, time\n"
                "while not pathlib.Path(os.environ['WF_RELEASE']).exists(): time.sleep(0.01)\n"
                "print('released')\n")
        relay = self.start({"id": "hold", "command": PYTHON, "args": ["-c", hold],
                            "env": {"WF_RELEASE": release}},
                           env={"AGENT_RELAY_MAX_WORKFLOWS": "1"})
        status, held = relay.request("POST", "/v1/workflows", {
            "steps": [{"id": "only", "agentId": "hold", "input": "hold the slot"}]})
        self.assertEqual(status, 202, held)
        _, current = relay.request("GET", f"/v1/workflows/{held['id']}")
        self.assertNotIn(current["status"], TERMINAL)

        status, body = relay.request("POST", "/v1/workflows", {
            "steps": [{"id": "only", "agentId": "hold", "input": "no room"}]})
        self.assertEqual(status, 503, body)
        self.assertEqual(body["error"], "workflow_capacity_reached")
        # The refusal left the store alone: the held run is still the only one.
        _, listing = relay.request("GET", "/v1/workflows")
        self.assertEqual([workflow["id"] for workflow in listing["workflows"]], [held["id"]])

        with open(release, "w", encoding="utf-8") as handle:
            handle.write("finish")
        self.assertEqual(wait(relay, held["id"])["status"], "completed")
        # With the run finished, the same full store now makes room and admits new work.
        status, accepted = relay.request("POST", "/v1/workflows", {
            "steps": [{"id": "only", "agentId": "hold", "input": "room again"}]})
        self.assertEqual(status, 202, accepted)
        self.assertNotEqual(accepted["id"], held["id"])
        self.assertEqual(wait(relay, accepted["id"])["status"], "completed")

    def test_refuses_more_steps_than_the_limit(self):
        relay = self.start(echo(), env={"AGENT_RELAY_MAX_STEPS": "2"})
        self.assertEqual(relay.request("GET", "/healthz")[1]["limits"]["maxSteps"], 2)
        status, body = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "a", "agentId": "echo", "input": "1"},
            {"id": "b", "agentId": "echo", "input": "2"},
            {"id": "c", "agentId": "echo", "input": "3"}]})
        self.assertEqual((status, body["error"]), (400, "invalid_steps"))

    def test_advertises_workflow_limits_on_healthz(self):
        relay = self.start(echo())
        _, health = relay.request("GET", "/healthz")
        self.assertEqual(health["limits"]["maxSteps"], 64)
        self.assertEqual(health["limits"]["maxForEach"], 32)

    def test_rejects_a_step_that_points_its_cwd_outside_the_allowed_roots(self):
        relay = self.start({"id": "rooted", "command": PYTHON, "args": ["-c", ECHO],
                            "allowedRoots": [self.data]})
        status, body = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "a", "agentId": "rooted", "input": "x", "cwd": tempfile.gettempdir() + "/.."},
        ]})
        self.assertEqual(status, 400)
        self.assertEqual(body["error"], "cwd_not_allowed")

    def test_accepts_a_step_cwd_named_with_filesystem_bytes(self):
        if os.name != "posix":
            self.skipTest("surrogateescape directory names are POSIX-only")
        raw = os.path.join(os.fsencode(self.data), b"raw-\xff")
        try:
            os.mkdir(raw)
        except OSError:
            # APFS and other filesystems that reject non-UTF-8 names cannot exercise this.
            self.skipTest("the filesystem rejects a non-UTF-8 directory name")
        cwd = os.fsdecode(raw)
        relay = self.start({"id": "rooted", "command": PYTHON, "args": ["-c", ECHO],
                            "allowedRoots": [self.data]})
        workflow = run(relay, {"steps": [
            {"id": "a", "agentId": "rooted", "input": "x", "cwd": cwd},
        ]})
        self.assertEqual(workflow["status"], "completed")
        self.assertEqual(steps_of(workflow)["a"]["output"], "x")

    # ------------------------------------------------------- the admission line

    def test_admit_below_warn_refuses_a_warn_verdict_and_still_admits_a_calm_one(self):
        # The owner's gate: no new work while the host reports memory-pressure warning, which
        # the critical-only rule would have let through. The probe answers from a file, so the
        # verdict is what the test makes it.
        level = self.path("level")
        sysctl = self.path("sysctl")
        with open(sysctl, "w", encoding="utf-8") as handle:
            handle.write(
                '#!/bin/sh\ncase "$2" in\n'
                f'  vm.memory_pressure) cat "{level}" ;;\n'
                "  kern.memorystatus_level) echo 60 ;;\n"
                '  vm.swapusage) echo "total = 2048.00M  used = 100.00M  free = 1948.00M'
                '  (encrypted)" ;;\n'
                "  *) exit 1 ;;\nesac\n")
        os.chmod(sysctl, 0o755)
        with open(level, "w", encoding="utf-8") as handle:
            handle.write("1\n")
        relay = self.start(echo(), env={"AGENT_RELAY_ADMIT_BELOW": "warn",
                                        "AGENT_RELAY_SYSCTL": sysctl})
        _, reading = relay.request("GET", "/v1/pressure")
        self.assertEqual((reading["verdict"], reading["admitBelow"]), ("warn", "warn"))

        status, body = relay.request("POST", "/v1/workflows", {
            "steps": [{"id": "only", "agentId": "echo", "input": "never runs"}]})
        self.assertEqual(status, 503)
        self.assertEqual(body["error"], "device_pressure")
        self.assertIn("the kernel reports memory pressure warning", body["message"])
        self.assertEqual(body["pressure"]["admitBelow"], "warn")
        _, listing = relay.request("GET", "/v1/workflows")
        self.assertEqual(listing["workflows"], [])

        with open(level, "w", encoding="utf-8") as handle:
            handle.write("0\n")
        status, submitted = relay.request("POST", "/v1/workflows", {
            "steps": [{"id": "only", "agentId": "echo", "input": "runs"}]})
        self.assertEqual(status, 202)
        self.assertEqual(wait(relay, submitted["id"])["status"], "completed")


if __name__ == "__main__":
    unittest.main()
