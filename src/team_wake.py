"""Bounded automatic wakes for workers with previously dispatched assignments."""
import hashlib
import logging
import time

from team_execution import ACTIVE
from teams import MESSAGE_KINDS

DISCUSSION_KINDS = set(MESSAGE_KINDS)
# A refusal that repeats until the run or assignment changes must not read as an
# unexpected failure, and it must not stop later recipients from being woken.
EXPECTED_REJECTIONS = frozenset({
    "assignment_active", "phase_gate", "spec_not_approved", "concurrency_limit",
    "agent_not_configured", "run_closed", "time_limit", "dependency_not_ready",
    "worktree_provenance_missing", "source_repo_not_allowed", "communication_none",
    "role_not_supported", "unknown_role", "role_delivery_unsupported", "team_owner_token_exposed",
})


class TeamWake:
    """Dispatch at most one durable wake for an unread addressed discussion event.

    ``dispatch`` receives ``(run_id, assignment_id, request_id, provenance)``.
    The callback owns trusted credentials and dispatch context; provenance never
    contains credentials and is recovered from the TeamStore after restart.
    """

    def __init__(self, store, dispatch, communication_for=None):
        self.store = store
        self.dispatch = dispatch
        self.communication_for = communication_for or (lambda _agent_id: "poll")

    def wake(self, run_id, participant_id=None):
        run = self.store.get_run(run_id)
        if run["closed"]:
            return [self._skipped("run_closed")]
        maximum = run.get("limits", {}).get("max_elapsed_seconds")
        started = run.get("window_started") or run["created"]
        if maximum is not None and time.time() - started >= maximum:
            return [self._skipped("time_limit")]
        assignments = {a["participant_id"]: a for a in run.get("assignments", [])}
        participant_rows = {p["id"]: p for p in run.get("participants", []) if p["role"] != "lead"}
        participants = set(participant_rows)
        if participant_id is not None:
            participants &= {participant_id}
        results = []
        attempts = self.store.list_attempts(run_id)
        by_request = {attempt["request_id"]: attempt for attempt in attempts}
        active_by_assignment = {attempt["assignment_id"]: attempt for attempt in attempts
                                if attempt["status"] in ACTIVE}
        for recipient in sorted(participants):
            assignment = assignments.get(recipient)
            if not assignment:
                continue
            revision = assignment["revision"]
            provenance = self.store.get_dispatch_provenance(run_id, assignment["id"], revision)
            if provenance is None:
                continue
            inbox = self.store.list_inbox(run_id, recipient, unread_only=True)
            new_events = [event for event in inbox
                          if event["kind"] in DISCUSSION_KINDS
                          and event["seq"] > provenance["after_seq"]]
            if not new_events:
                continue
            if self.communication_for(participant_rows[recipient].get("agentId")) == "none":
                event = new_events[0]
                self.store.record_wake_blocked(run_id, recipient, assignment["id"],
                                               event["id"], "communication_none")
                results.append(self._result(event, assignment, "skipped",
                                            "communication_none", None))
                continue
            for event in new_events:
                request_id = self._request_id(run_id, assignment["id"], revision, event["id"])
                existing = by_request.get(request_id)
                if existing:
                    results.append(self._result(event, assignment, "skipped", "already_processed", existing))
                    continue
                active = active_by_assignment.get(assignment["id"])
                if active:
                    results.append(self._result(event, assignment, "skipped", "assignment_active", active))
                    break
                try:
                    attempt = self.dispatch(run_id, assignment["id"], request_id, provenance)
                except Exception as exc:
                    code = getattr(exc, "code", "dispatch_failed")
                    if code in EXPECTED_REJECTIONS:
                        results.append(self._result(event, assignment, "skipped", code, None))
                    else:
                        logging.exception("unexpected team wake failure run=%s assignment=%s",
                                          run_id, assignment["id"])
                        results.append(self._result(event, assignment, "failed", code, None))
                    break
                results.append(self._result(event, assignment, "dispatched", None, attempt))
                # A single inbound message can create at most one new attempt per call.
                return results
        return results

    @staticmethod
    def _skipped(reason):
        return {"event_id": None, "assignment_id": None, "status": "skipped",
                "reason": reason, "attempt": None}

    @staticmethod
    def _request_id(run_id, assignment_id, revision, event_id):
        raw = "\0".join((run_id, assignment_id, str(revision), event_id))
        return "wake:" + hashlib.sha256(raw.encode("utf-8")).hexdigest()

    @staticmethod
    def _result(event, assignment, status, reason, attempt):
        return {"event_id": event["id"], "assignment_id": assignment["id"],
                "status": status, "reason": reason, "attempt": attempt}
