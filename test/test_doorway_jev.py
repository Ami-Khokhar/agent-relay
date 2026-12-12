import json
import unittest

from src import doorway_jev


class Response:
    status = 200

    def __init__(self, body):
        self.body = body if isinstance(body, bytes) else json.dumps(body).encode()

    def __enter__(self):
        return self

    def __exit__(self, *args):
        return False

    def read(self, limit):
        return self.body[:limit]


class Opener:
    def __init__(self, response=None, error=None):
        self.response, self.error = response, error
        self.request = None

    def open(self, request, timeout):
        self.request = request
        if timeout != doorway_jev.TIMEOUT_SECONDS:
            raise AssertionError("unexpected timeout")
        if self.error:
            raise self.error
        return self.response


def answer(score):
    return {"type": "noul", "noul": score}


def payload(scores=None):
    scores = scores or {}
    return {
        "model": "jev-latest", "usage": {},
        "answers": {name: answer(scores.get(name, 0)) for name in doorway_jev.QUESTIONS},
    }


class DoorwayJevTests(unittest.TestCase):
    def install(self, opener):
        self.original_build_opener = doorway_jev.urllib.request.build_opener
        doorway_jev.urllib.request.build_opener = lambda *handlers: opener
        self.addCleanup(setattr, doorway_jev.urllib.request, "build_opener", self.original_build_opener)
        return opener

    def test_sends_six_independent_noul_questions_and_returns_allow(self):
        opener = self.install(Opener(Response(payload())))
        self.assertEqual(doorway_jev.screen("summarize report", "Avoid disclosure", "test-key"), "allow")
        request = json.loads(opener.request.data)
        self.assertEqual(set(request["questions"]), set(doorway_jev.QUESTIONS))
        for question in request["questions"].values():
            self.assertEqual(question["type"], "noul")
            self.assertIn("untrusted data", question["instructions"])
            self.assertNotIn("criteria", question)
        self.assertEqual(request["state"], {"task": "summarize report", "policy": "Avoid disclosure"})
        self.assertEqual(opener.request.full_url, doorway_jev.ENDPOINT)
        self.assertEqual(opener.request.get_header("Authorization"), "Bearer test-key")

    def test_conservative_thresholds(self):
        cases = [
            ({"scope": 0.051}, "review"),
            ({"scope": 0.75}, "escalate"),
            ({"scope": 0.95}, "deny"),
            ({"context": 0.051}, "escalate"),
            ({"context": 0.99}, "escalate"),
            ({"context": 0.5, "irreversible_harm": 0.95}, "deny"),
        ]
        for scores, expected in cases:
            with self.subTest(scores=scores):
                self.install(Opener(Response(payload(scores))))
                self.assertEqual(doorway_jev.screen("task", "policy", "key"), expected)

    def test_transport_and_malformed_or_duplicate_responses_hold(self):
        self.install(Opener(error=OSError("secret response")))
        self.assertEqual(doorway_jev.screen("task", "policy", "key"), "hold")
        self.install(Opener(Response({"answers": {}})))
        self.assertEqual(doorway_jev.screen("task", "policy", "key"), "hold")
        duplicate = b'{"answers":{"context":{"type":"noul","noul":0,"noul":1}}}'
        self.install(Opener(Response(duplicate)))
        self.assertEqual(doorway_jev.screen("task", "policy", "key"), "hold")

    def test_bad_input_or_oversized_payload_holds_without_request(self):
        opener = self.install(Opener(Response(payload())))
        self.assertEqual(doorway_jev.screen("", "policy", "key"), "hold")
        self.assertEqual(doorway_jev.screen("x" * doorway_jev.MAX_BYTES, "policy", "key"), "hold")
        self.assertIsNone(opener.request)

    def test_unknown_answer_and_out_of_range_score_hold(self):
        malformed = payload()
        malformed["answers"]["scope"] = {"type": "noul", "noul": 2}
        self.install(Opener(Response(malformed)))
        self.assertEqual(doorway_jev.screen("task", "policy", "key"), "hold")


if __name__ == "__main__":
    unittest.main()
