"""HTTP boundaries for durable team coordination."""
from __future__ import annotations

import json
import os
import sqlite3
import sys
import tempfile
import threading
import unittest
from http.server import ThreadingHTTPServer
from pathlib import Path
from unittest import mock
from urllib.error import HTTPError
from urllib.request import Request, urlopen

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))
import server
import team_git
from teams import TeamStore

EXAMPLE_REGISTRY = os.path.join(
    os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "config", "agents.example.json")


class TeamAPI(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.old = {name: getattr(server, name) for name in
                    ("TOKEN", "STATE_DIR", "TEAM_STORE", "TEAM_EXECUTOR", "TEAM_WAKER",
                     "TEAM_CREDENTIALS", "TEAM_RECONCILER_STARTED", "TEAM_RECOVERY_DONE",
                     "AGENTS", "REGISTRY_ROLES", "ALLOWED_ORIGINS")}
        server.TOKEN = "owner-secret"
        server.STATE_DIR = self.tmp.name
        server.TEAM_STORE = TeamStore(os.path.join(self.tmp.name, "teams.sqlite3"))
        server.TEAM_EXECUTOR = None
        server.TEAM_WAKER = None
        server.TEAM_RECONCILER_STARTED = True
        server.TEAM_RECOVERY_DONE = True
        server.TEAM_CREDENTIALS = {}
        server.AGENTS = {"worker-config": {"id": "worker-config", "type": "codex", "model": "m"}}
        server.REGISTRY_ROLES = {}
        server.ALLOWED_ORIGINS = set()
        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), server.Handler)
        self.thread = threading.Thread(target=self.httpd.serve_forever, args=(0.02,), daemon=True)
        self.thread.start()
        self.base = "http://127.0.0.1:%s" % self.httpd.server_port

    def tearDown(self):
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=2)
        for name, value in self.old.items():
            setattr(server, name, value)
        self.tmp.cleanup()

    def call(self, method, path, token="owner-secret", body=None, origin=None):
        headers = {}
        if token is not None:
            headers["authorization"] = "Bearer " + token
        if body is not None:
            headers["content-type"] = "application/json"
        if origin is not None:
            headers["origin"] = origin
        data = json.dumps(body).encode() if body is not None else None
        req = Request(self.base + path, data=data, method=method, headers=headers)
        try:
            response = urlopen(req, timeout=3)
        except HTTPError as error:
            self.last_headers = error.headers
            return error.code, json.loads(error.read()) if "json" in error.headers.get("content-type", "") else {}
        self.last_headers = response.headers
        raw = response.read()
        return response.status, json.loads(raw) if raw and "json" in response.headers.get("content-type", "") else raw

    def create_team(self):
        status, result = self.call("POST", "/v1/teams", body={
            "objective": "Review this change",
            "participants": [{"id": "reviewer-a", "agentId": "worker-config", "role": "reviewer"}],
        })
        self.assertEqual(status, 201, result)
        return result["team"]["id"]

    def credential(self, run_id, participant_id="reviewer-a"):
        status, result = self.call("POST", "/v1/teams/%s/credentials" % run_id,
                                   body={"participantId": participant_id})
        self.assertEqual(status, 201, result)
        return result["token"]

    def test_worker_credential_is_scoped_and_actor_is_not_client_selected(self):
        run_id = self.create_team()
        token = self.credential(run_id)
        status, result = self.call("POST", "/v1/teams/%s/assignments" % run_id,
                                   token=token, body={"participantId": "reviewer-a", "assignment": "review"})
        self.assertEqual(status, 403)
        self.assertEqual(result["error"], "forbidden")

        status, assigned = self.call("POST", "/v1/teams/%s/assignments" % run_id,
                                     body={"participantId": "reviewer-a", "assignment": "review"})
        self.assertEqual(status, 200, assigned)
        assignment_id = assigned["team"]["assignments"][0]["id"]
        status, posted = self.call("POST", "/v1/teams/%s/messages" % run_id, token=token,
                                   body={"recipientId": "lead", "body": "Evidence attached",
                                         "assignmentId": assignment_id, "actor": "lead"})
        self.assertEqual(status, 200, posted)
        self.assertEqual(posted["team"]["events"][-1]["actor"], "reviewer-a")
        self.assertEqual(self.call("GET", "/v1/agents", token=token)[0], 403)

    def test_creation_resolves_agent_and_rejects_unknown_agent_and_lead_credential(self):
        status, result = self.call("POST", "/v1/teams", body={
            "objective": "x", "participants": [{"id": "r", "agentId": "missing"}]})
        self.assertEqual(status, 400)
        self.assertEqual(result["error"], "unknown_agent")
        status, malformed = self.call("POST", "/v1/teams", body={
            "objective": "x", "participants": [{"id": "r", "agentId": []}]})
        self.assertEqual(status, 400)
        self.assertEqual(malformed["error"], "invalid_participant")
        run_id = self.create_team()
        self.assertEqual(self.call("POST", "/v1/teams/%s/credentials" % run_id,
                                   body={"participantId": "lead"})[0], 400)

    def test_missing_team_and_malformed_participant_ids_are_client_errors(self):
        self.assertEqual(self.call("GET", "/v1/teams/missing-run")[0], 404)
        run_id = self.create_team()
        status, result = self.call("POST", "/v1/teams/%s/credentials" % run_id,
                                   body={"participantId": []})
        self.assertEqual(status, 400)
        self.assertEqual(result["error"], "invalid_participant")

    def test_credentials_are_process_local_and_do_not_grant_other_run_access(self):
        first, second = self.create_team(), self.create_team()
        token = self.credential(first)
        self.assertEqual(self.call("GET", "/v1/teams/%s" % first, token=token)[0], 200)
        self.assertEqual(self.call("GET", "/v1/teams/%s" % second, token=token)[0], 403)
        # A fresh store instance sees the durable run, while a fresh process credential map
        # rejects the old bearer capability.
        server.TEAM_STORE = TeamStore(os.path.join(self.tmp.name, "teams.sqlite3"))
        server.TEAM_CREDENTIALS = {}
        self.assertEqual(self.call("GET", "/v1/teams/%s" % first, token=token)[0], 401)
        self.assertEqual(self.call("GET", "/v1/teams", token="owner-secret")[1]["teams"][0]["id"], first)

    def test_a_read_only_credential_reaches_its_own_team_view_and_nothing_else(self):
        status, created = self.call("POST", "/v1/teams", body={
            "objective": "Review this change",
            "participants": [{"id": "reviewer-a", "agentId": "worker-config", "role": "reviewer"},
                             {"id": "implementer-b", "agentId": "worker-config"}]})
        self.assertEqual(status, 201, created)
        run_id = created["team"]["id"]
        for participant_id, assignment in (("reviewer-a", "review it"),
                                           ("implementer-b", "edit it")):
            self.assertEqual(self.call("POST", "/v1/teams/%s/assignments" % run_id, body={
                "participantId": participant_id, "assignment": assignment})[0], 200)
        records = {
            "summary": {"summary": "lead-summary-sentinel"},
            "questions": {"question": "user-question-sentinel"},
            "artifacts": {"kind": "report", "title": "lead artifact", "uri": "private-uri-sentinel"},
            "messages": {"recipientId": "implementer-b", "body": "peer-assignment-note-sentinel"},
        }
        for route, body in records.items():
            status, result = self.call("POST", f"/v1/teams/{run_id}/{route}", body=body)
            self.assertEqual(status, 200, result)
        status, posted = self.call("POST", f"/v1/teams/{run_id}/messages", body={
            "recipientId": "reviewer-a", "body": "reviewer-addressed-note-sentinel"})
        self.assertEqual(status, 200, posted)
        server._remember_team_token("read-only-token", run_id, "reviewer-a", scope="read_only")
        status, view = self.call("GET", "/v1/teams/%s" % run_id, token="read-only-token")
        self.assertEqual(status, 200, view)
        self.assertEqual(set(view["team"]["inbox"]), {"reviewer-a"})
        self.assertNotIn("provenance", view["team"])
        # Another worker's assignment text stays out of the participant's view, and so
        # does the lead's assignment event, which repeats that text.
        self.assertEqual([assignment["participant_id"] for assignment in view["team"]["assignments"]],
                         ["reviewer-a"])
        own_assignment = view["team"]["assignments"][0]["id"]
        code, response = self.call("POST", f"/v1/teams/{run_id}/messages", token="read-only-token",
                                   body={"recipientId": "lead", "body": "reviewer response",
                                         "assignmentId": own_assignment})
        self.assertEqual(code, 200, response)
        for scoped in (view["team"], response["team"]):
            self.assertFalse({"summary", "questions", "artifacts", "provenance"} & scoped.keys())
            rendered = json.dumps(scoped)
            for private in ("edit it", "lead-summary-sentinel", "user-question-sentinel",
                            "private-uri-sentinel", "peer-assignment-note-sentinel"):
                self.assertNotIn(private, rendered)
                self.assertIn(private, json.dumps(posted["team"]))
            self.assertIn("reviewer-addressed-note-sentinel", rendered)

        self.assertEqual(self.call("GET", "/v1/teams/%s/summary" % run_id,
                                   token="read-only-token")[1]["error"], "read_only_scope")
        self.assertEqual(self.call("POST", "/v1/teams/%s/assignments" % run_id,
                                   token="read-only-token",
                                   body={"participantId": "reviewer-a",
                                         "assignment": "edit"})[0], 403)

    def test_tracked_requests_are_refused_instead_of_silently_dropped(self):
        run_id = self.create_team()
        path = "/v1/teams/" + run_id
        for token in ("owner-secret", self.credential(run_id)):
            status, body = self.call("GET", path + "/requests", token=token)
            self.assertEqual((status, body["error"]), (400, "native_relay_required"))
        before = server.TEAM_STORE.get_run(run_id)["events"]
        for extra in ({"requestKind": "blocker"}, {"replyTo": "does-not-exist"}):
            status, body = self.call("POST", path + "/messages", body={
                "recipientId": "reviewer-a", "body": "Which schema?", **extra})
            self.assertEqual((status, body["error"]), (400, "native_relay_required"), extra)
        self.assertEqual(server.TEAM_STORE.get_run(run_id)["events"], before)

    def test_minting_replaces_the_participants_previous_credential(self):
        run_id = self.create_team()
        first = self.credential(run_id)
        second = self.credential(run_id)
        self.assertNotEqual(first, second)
        self.assertEqual(self.call("GET", "/v1/teams/%s" % run_id, token=first)[0], 401)
        self.assertEqual(self.call("GET", "/v1/teams/%s" % run_id, token=second)[0], 200)

    def test_reopen_is_owner_only_and_requires_a_working_phase(self):
        run_id = self.create_team()
        token = self.credential(run_id)
        self.assertEqual(self.call("POST", "/v1/teams/%s/close" % run_id, body={})[0], 200)
        # Closing revokes the run's participant credentials.
        self.assertEqual(self.call("POST", "/v1/teams/%s/reopen" % run_id, token=token,
                                   body={"phase": "review"})[0], 401)
        token = self.credential(run_id)
        self.assertEqual(self.call("POST", "/v1/teams/%s/reopen" % run_id, token=token,
                                   body={"phase": "review"})[0], 403)
        self.assertEqual(self.call("POST", "/v1/teams/%s/reopen" % run_id, body={})[0], 400)
        self.assertEqual(self.call("POST", "/v1/teams/%s/reopen" % run_id,
                                   body={"phase": "complete"})[0], 400)
        status, reopened = self.call("POST", "/v1/teams/%s/reopen" % run_id, body={"phase": "review"})
        self.assertEqual(status, 200, reopened)
        self.assertFalse(reopened["team"]["closed"])

    def test_participant_view_hides_other_participants_attempts(self):
        status, created = self.call("POST", "/v1/teams", body={
            "objective": "Split the reading",
            "participants": [{"id": "reviewer-a", "agentId": "worker-config", "role": "reviewer"},
                             {"id": "reviewer-b", "agentId": "worker-config", "role": "reviewer"}],
        })
        self.assertEqual(status, 201, created)
        run_id = created["team"]["id"]
        status, assigned = self.call("POST", "/v1/teams/%s/assignments" % run_id, body={
            "participantId": "reviewer-b", "assignment": "read the specification",
            "purpose": "research"})
        self.assertEqual(status, 200, assigned)
        assignment = assigned["team"]["assignments"][0]
        server.TEAM_STORE.prepare_attempt(run_id, assignment["id"], "req-b",
                                          "private prompt for reviewer-b",
                                          assignment["revision"], purpose="research")
        token_a = self.credential(run_id, "reviewer-a")
        status, view = self.call("GET", "/v1/teams/%s" % run_id, token=token_a)
        self.assertEqual(status, 200, view)
        self.assertEqual(view["team"]["attempts"], [])
        status, owner_view = self.call("GET", "/v1/teams/%s" % run_id)
        self.assertEqual(len(owner_view["team"]["attempts"]), 1)


    def test_refused_dispatch_is_rejected_before_provisioning_a_worktree(self):
        _, created = self.call("POST", "/v1/teams", body={
            "objective": "edit", "participants": [{"id": "worker", "agentId": "worker-config"}]})
        run_id = created["team"]["id"]
        _, assigned = self.call("POST", f"/v1/teams/{run_id}/assignments", body={
            "participantId": "worker", "assignment": "implement"})
        assignment_id = assigned["team"]["assignments"][0]["id"]
        self.call("POST", f"/v1/teams/{run_id}/close", body={})
        provenance = {"source_repo": os.path.abspath(self.tmp.name),
                      "base_commit": "a" * 40, "after_seq": 0}
        with mock.patch.object(server, "provision_edit_worktree") as provision:
            with self.assertRaises(server.TeamExecutionError) as err:
                server._team_dispatch_callback(server.TEAM_STORE, run_id, assignment_id,
                                               "request-1", provenance)
        self.assertEqual(err.exception.code, "run_closed")
        provision.assert_not_called()

    def test_read_only_team_dispatch_refuses_when_owner_token_is_in_environment(self):
        server.AGENTS["worker-config"].update({
            "type": "stdio", "command": sys.executable,
            "args": ["-c", "import sys; sys.stdin.read()"],
            "readOnly": {"sandbox": True}})
        _, created = self.call("POST", "/v1/teams", body={
            "objective": "review", "participants": [{"id": "worker", "agentId": "worker-config"}]})
        run_id = created["team"]["id"]
        _, assigned = self.call("POST", f"/v1/teams/{run_id}/assignments", body={
            "participantId": "worker", "assignment": "research", "purpose": "research"})
        assignment_id = assigned["team"]["assignments"][0]["id"]
        with mock.patch.dict(os.environ, {"AGENT_RELAY_TOKEN": "owner-secret"}), \
                mock.patch.object(server, "_sandbox_available", return_value=True):
            status, refused = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
                "assignmentId": assignment_id, "requestId": "exposed-owner"})
        self.assertEqual((status, refused["error"]), (409, "team_owner_token_exposed"))
        self.assertIn("token file", refused["message"])
        self.assertEqual(server.TEAM_STORE.list_attempts(run_id), [])

    def test_shipped_roleless_worker_gets_an_unresolved_default_but_explicit_unknown_is_refused(self):
        agents, roles = server.load_registry(EXAMPLE_REGISTRY, with_roles=True)
        server.AGENTS, server.REGISTRY_ROLES = agents, roles
        status, created = self.call("POST", "/v1/teams", body={
            "objective": "onboard", "participants": [{"id": "claude", "agentId": "claude"}]})
        self.assertEqual(status, 201, created)
        run_id = created["team"]["id"]
        _, view = self.call("GET", f"/v1/teams/{run_id}")
        participant = next(p for p in view["team"]["participants"] if p["id"] == "claude")
        self.assertTrue(participant["roleUnresolved"])
        status, refused = self.call("POST", "/v1/teams", body={
            "objective": "onboard",
            "participants": [{"id": "claude", "agentId": "claude", "role": "worker"}]})
        self.assertEqual((status, refused["error"]), (400, "unknown_role"))

    def test_team_creation_honours_declared_roles_and_reports_capability(self):
        server.AGENTS["worker-config"].update({
            "communication": "push", "roles": ["reviewer"],
            "_roles": [{"id": "reviewer", "description": "Reviews.",
                        "instructions": "Review the change.", "delivery": "prepend",
                        "inputHeader": None}],
            "_role": {"id": "reviewer", "description": "Reviews.",
                      "instructions": "Review the change.", "delivery": "prepend",
                      "inputHeader": None},
        })
        server.REGISTRY_ROLES = {"reviewer": server.AGENTS["worker-config"]["_role"]}
        status, created = self.call("POST", "/v1/teams", body={
            "objective": "Review", "participants": [{"id": "r", "agentId": "worker-config",
                                                     "role": "reviewer"}]})
        self.assertEqual(status, 201, created)
        run_id = created["team"]["id"]
        status, unsupported = self.call("POST", "/v1/teams", body={
            "objective": "Review", "participants": [{"id": "w", "agentId": "worker-config",
                                                     "role": "implementer"}]})
        self.assertEqual((status, unsupported["error"]), (400, "role_not_supported"))
        _, view = self.call("GET", f"/v1/teams/{run_id}")
        participant = next(p for p in view["team"]["participants"] if p["id"] == "r")
        self.assertEqual(participant["communication"], "push")
        self.assertEqual(participant["roles"], ["reviewer"])
        self.assertFalse(participant["roleUnresolved"])

    def test_team_creation_refuses_an_unknown_role_when_the_registry_defines_roles(self):
        role = {"id": "reviewer", "description": "Reviews.",
                "instructions": "Review the change.", "delivery": "prepend", "inputHeader": None}
        server.REGISTRY_ROLES = {"reviewer": role}
        status, refused = self.call("POST", "/v1/teams", body={
            "objective": "Review", "participants": [{"id": "r", "agentId": "worker-config",
                                                     "role": "worker"}]})
        self.assertEqual((status, refused["error"]), (400, "unknown_role"))

    def test_legacy_participant_role_without_registry_instructions_is_marked_unresolved(self):
        _, created = self.call("POST", "/v1/teams", body={
            "objective": "Legacy", "participants": [{"id": "w", "agentId": "worker-config",
                                                     "role": "worker"}]})
        run_id = created["team"]["id"]
        _, view = self.call("GET", f"/v1/teams/{run_id}")
        participant = next(p for p in view["team"]["participants"] if p["id"] == "w")
        self.assertTrue(participant["roleUnresolved"])
        self.assertEqual(participant["roles"], [])
        self.assertEqual(participant["communication"], "poll")

    def test_dispatch_to_none_participant_is_refused_before_provisioning(self):
        server.AGENTS["worker-config"]["communication"] = "none"
        _, created = self.call("POST", "/v1/teams", body={
            "objective": "edit", "participants": [{"id": "worker", "agentId": "worker-config"}]})
        run_id = created["team"]["id"]
        _, assigned = self.call("POST", f"/v1/teams/{run_id}/assignments", body={
            "participantId": "worker", "assignment": "implement"})
        assignment_id = assigned["team"]["assignments"][0]["id"]
        with mock.patch.object(server, "provision_edit_worktree") as provision:
            status, refused = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
                "assignmentId": assignment_id, "requestId": "request-none",
                "sourceRepo": os.path.abspath(self.tmp.name), "baseCommit": "a" * 40})
        self.assertEqual((status, refused["error"]), (409, "communication_none"))
        self.assertIn("worker-config", refused["message"])
        provision.assert_not_called()
        self.assertEqual(server.TEAM_STORE.list_attempts(run_id), [])

    def test_board_assets_show_roster_capability_and_read_only_peer_sections(self):
        status, script = self.call("GET", "/board/board.js")
        self.assertEqual(status, 200)
        text = script.decode() if isinstance(script, bytes) else script
        self.assertIn("communication", text)
        self.assertIn("roles", text)
        self.assertIn("Peer questions and requests", text)
        self.assertIn("Blocked handoffs", text)
        self.assertNotIn("post_team_message", text)
        self.assertNotIn("assign_team_work", text)

    def test_resume_route_is_owner_only_and_refuses_a_non_editing_assignment(self):
        team = self.create_team()
        status, assigned = self.call("POST", f"/v1/teams/{team}/assignments", body={
            "participantId": "reviewer-a", "assignment": "Review it", "purpose": "review"})
        self.assertEqual(status, 200, assigned)
        assignment_id = assigned["team"]["assignments"][0]["id"]
        status, result = self.call("POST", f"/v1/teams/{team}/resume",
                                   body={"assignmentId": assignment_id})
        self.assertEqual((status, result["error"]), (409, "resume_not_editing"))
        status, credential = self.call("POST", f"/v1/teams/{team}/credentials",
                                       body={"participantId": "reviewer-a"})
        self.assertEqual(status, 201, credential)
        status, result = self.call("POST", f"/v1/teams/{team}/resume",
                                   token=credential["token"],
                                   body={"assignmentId": assignment_id})
        self.assertEqual(status, 403, result)
        self.assertEqual(self.call("POST", f"/v1/teams/{team}/resume", body={})[0], 400)

    def test_status_does_not_open_or_recover_dormant_team_store(self):
        team = self.create_team()
        token = self.credential(team)
        status, active = self.call("GET", "/v1/status")
        self.assertEqual(status, 200)
        self.assertEqual(active["teams"], 1)
        self.assertEqual(self.call("GET", "/v1/status", token=None)[0], 401)
        with mock.patch.object(server.TEAM_STORE, "count_runs", side_effect=sqlite3.OperationalError("locked")):
            locked_status, locked = self.call("GET", "/v1/status")
            self.assertEqual(locked_status, 200)
            self.assertIsNone(locked["teams"])
            self.assertEqual(locked["agents"], active["agents"])
        self.assertEqual(set(active), {"agents", "tasks", "teams", "workflows", "sessions", "active", "queued"})
        server.TEAM_STORE = None
        server.TEAM_RECOVERY_DONE = False
        server.TEAM_RECONCILER_STARTED = False
        with mock.patch.object(server.Handler, "_team_store", side_effect=AssertionError("recovery started")), \
             mock.patch.object(server, "_team_executor", side_effect=AssertionError("executor started")):
            status, dormant = self.call("GET", "/v1/status")
            self.assertEqual(status, 200, dormant)
            self.assertIsNone(dormant["teams"])
            self.assertEqual(self.call("GET", "/v1/status", token=token)[0], 403)
            self.assertIsNone(server.TEAM_STORE)
            self.assertFalse(server.TEAM_RECOVERY_DONE)
            self.assertFalse(server.TEAM_RECONCILER_STARTED)
        os.unlink(os.path.join(self.tmp.name, "teams.sqlite3"))
        self.assertEqual(self.call("GET", "/v1/status")[1]["teams"], 0)

    def test_a_second_relay_cannot_open_the_team_state(self):
        server.STATE_DIR = Path(self.tmp.name)
        server.TEAM_STORE = None
        fd = team_git.acquire(server.STATE_DIR / "teams.lock", 0.5, "busy")
        try:
            status, body = self.call("GET", "/v1/teams")
            self.assertEqual((status, body["error"]), (409, "state_dir_locked"))
        finally:
            team_git.release(fd)
            server.TEAM_STORE = None

    def test_board_static_allowlist_is_same_origin_read_only_and_not_cached(self):
        status, page = self.call("GET", "/board/")
        self.assertEqual(status, 200)
        self.assertIn(b"kept in memory only", page)
        self.assertEqual(self.last_headers.get("cache-control"), "no-store")
        self.assertEqual(self.call("GET", "/board/", token=None,
                                   origin="https://other.example")[0], 403)
        self.assertEqual(self.call("GET", "/board/secret.json")[0], 404)
        self.assertEqual(self.call("POST", "/board/")[0], 405)


class TeamReconcileLoop(unittest.TestCase):
    def setUp(self):
        self.old = {name: getattr(server, name)
                    for name in ("TEAM_STORE", "TEAM_RECONCILER_STOP")}

    def tearDown(self):
        for name, value in self.old.items():
            setattr(server, name, value)

    def test_a_failed_run_listing_keeps_the_loop_alive(self):
        class StopAfter:
            def __init__(self, iterations):
                self.iterations = iterations
                self.calls = 0

            def wait(self, _timeout):
                self.calls += 1
                return self.calls > self.iterations

        class FlakyStore:
            def __init__(self):
                self.listings = 0
                self.refreshed = []

            def list_runs(self):
                self.listings += 1
                if self.listings == 1:
                    raise sqlite3.OperationalError("database is locked")
                return [{"id": "run-1"}]

        store = FlakyStore()
        server.TEAM_STORE = store
        server.TEAM_RECONCILER_STOP = StopAfter(2)
        with mock.patch.object(server, "_refresh_team_run",
                               side_effect=lambda _s, run_id: store.refreshed.append(run_id)), \
             mock.patch.object(server, "_wake_team"):
            server._team_reconcile_loop()
        self.assertEqual(store.listings, 2)
        self.assertEqual(store.refreshed, ["run-1"])

if __name__ == "__main__":
    unittest.main()
