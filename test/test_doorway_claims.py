"""Bounded exhaustive check of one manual Funnel job using real SQLite transitions."""
from itertools import product
import unittest

from src import funnel_doorway as door


ACTIONS = ("approve", "lost_reply", "deny", "revoke", "wrong_digest", "expire")
NOW = 120


def expected_refusal(action, pending, live):
    """The refusal each action must give, from the job's and the key's state."""
    if action == "expire":
        return None
    if action == "revoke":
        return None if live else "unknown connector"
    if not pending:
        return "job_not_pending"
    if action == "deny":
        return None
    if not live:
        return "unauthorized"
    return {"wrong_digest": "approval_code_mismatch",
            "lost_reply": "unknown_dispatch_result; claim retained"}.get(action)


class DoorwayClaims(unittest.TestCase):
    def test_all_short_histories(self):
        # Shortest first so unittest -f reports a minimal counterexample.
        for length in range(1, 4):
            for history in product(ACTIONS, repeat=length):
                with self.subTest(history=history):
                    self.check_history(history)

    def check_history(self, history):
        db = door.connect(":memory:")
        try:
            self.exercise(db, history)
        finally:
            db.close()

    def exercise(self, db, history):
        profiles = {"toy": {"agentId": "reader", "cwd": "/tmp/toy", "input": "Read toy."}}
        key = door.issue(db, "client", ["toy"], profiles)
        pid = door.authenticate(db, "Bearer " + key, NOW)
        job = door.dispatch_tool(db, pid, profiles, "submit_job",
                                 {"profile": "toy", "requestId": "one"}, NOW)["jobId"]
        row, (payload, digest) = door.inspect_job(db, profiles, job, NOW)
        wrong = ("1" if digest[0] == "0" else "0") + digest[1:]
        now = NOW
        calls = []

        def relay(method, path, data):
            self.assertFalse(db.in_transaction, "dispatch before commit")
            state = db.execute("SELECT status FROM jobs WHERE id=?", (job,)).fetchone()[0]
            self.assertEqual(state, "claimed", "dispatch without a committed claim")
            self.assertEqual((method, path, data), ("POST", "/v1/tasks", payload))
            calls.append(action)
            if action == "lost_reply":
                return {}
            return {"id": "toy-task", "status": "queued"}

        pending = live = True
        for action in history:
            dispatches = pending and live and action in ("approve", "lost_reply")
            before = len(calls)
            refusal = None
            try:
                if action == "expire":
                    now = row["expires"]
                elif action == "deny":
                    door.deny(db, job, now)
                elif action == "revoke":
                    door.revoke(db, "client")
                else:
                    code = wrong if action == "wrong_digest" else digest
                    door.approve(db, profiles, job, code, relay, now)
            except door.Refusal as exc:
                refusal = str(exc)
            self.assertEqual(refusal, expected_refusal(action, pending, live),
                             f"wrong refusal at {action}")
            self.assertEqual(len(calls) - before, int(dispatches), f"dispatch mismatch at {action}")
            if action == "revoke":
                live = False
            elif action in ("deny", "expire") or dispatches:
                pending = False
