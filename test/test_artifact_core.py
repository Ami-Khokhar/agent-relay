"""Follow-up coverage for the artifact store, server and CLI.

Covers #410, #412, #420 and #425: input validation, session/presence
integrity, CLI URL handling and inbox/wait/release semantics.
"""
from __future__ import annotations

import http.client
import json
import os
import sys
import time
import unittest
from unittest import mock
from urllib import error as urlerror
from urllib import request as urlrequest

try:
    from test_artifacts import PAGE, ROOT, Artifacts
except ImportError:  # pragma: no cover - direct module run
    from test.test_artifacts import PAGE, ROOT, Artifacts

SRC = os.path.join(ROOT, "src")
if SRC not in sys.path:
    sys.path.insert(0, SRC)

import artifact_store  # noqa: E402


class ArtifactCoreTests(unittest.TestCase):
    def setUp(self):
        self.service = Artifacts()

    def tearDown(self):
        self.service.stop()

    def publish(self, html=PAGE, **extra):
        status, body = self.service.json(
            "POST", "/v1/publish", {"html": html, "title": "Quarterly review", **extra})
        self.assertEqual(status, 201, body)
        return body

    def comment(self, slug, body="Tighten this", **extra):
        status, comment = self.service.json(
            "POST", f"/v1/artifacts/{slug}/comments", {"body": body, **extra})
        self.assertEqual(status, 201, comment)
        return comment

    def expect(self, code, method, path, payload=None):
        with self.assertRaises(urlerror.HTTPError) as caught:
            self.service.json(method, path, payload)
        self.assertEqual(caught.exception.code, code, (method, path, payload))
        body = json.loads(caught.exception.read().decode() or "{}")
        caught.exception.close()
        return body

    # ------------------------------------------------------------- #410 host

    def test_a_rebound_non_loopback_host_header_is_rejected(self):
        request = urlrequest.Request(self.service.base + "/healthz")
        request.add_header("Host", "evil.example")
        with self.assertRaises(urlerror.HTTPError) as caught:
            urlrequest.urlopen(request, timeout=5)
        self.assertEqual(caught.exception.code, 400)
        self.assertEqual(json.loads(caught.exception.read())["error"], "invalid_host")
        caught.exception.close()

    def test_an_unread_request_body_closes_the_connection(self):
        connection = http.client.HTTPConnection("127.0.0.1", self.service.port, timeout=5)
        connection.request("POST", "/v1/artifacts", body=b'{"x": 1}',
                           headers={"content-type": "application/json",
                                    "x-artifacts-client": "1"})
        response = connection.getresponse()
        response.read()
        self.assertEqual(response.status, 405)
        self.assertEqual(response.getheader("Allow"), "GET")
        self.assertEqual((response.getheader("connection") or "").lower(), "close")
        connection.close()

    def test_publish_rejects_non_string_fields_before_writing(self):
        for name in ("title", "note", "session", "cwd", "slug"):
            body = self.expect(400, "POST", "/v1/publish", {"html": PAGE, name: 5})
            self.assertEqual(body["error"], "invalid_publish")
        _, listing = self.service.json("GET", "/v1/artifacts")
        self.assertEqual(listing["artifacts"], [])

    def test_structurally_incomplete_records_are_skipped_not_fatal(self):
        artifact = self.publish()
        broken = os.path.join(self.service.dir, "broken")
        os.makedirs(broken)
        with open(os.path.join(broken, "artifact.json"), "w", encoding="utf-8") as handle:
            json.dump({"slug": "broken", "title": "x", "versions": [],
                       "created": "2026-01-01T00:00:00Z",
                       "updated": "2026-01-01T00:00:00Z"}, handle)
        status, listing = self.service.json("GET", "/v1/artifacts")
        self.assertEqual(status, 200)
        self.assertEqual([item["slug"] for item in listing["artifacts"]], [artifact["slug"]])
        self.expect(404, "GET", "/v1/artifacts/broken")

    def test_artifact_csp_blocks_remote_subresources(self):
        artifact = self.publish()
        _, headers = self.service.headers(f"/a/{artifact['slug']}/raw?v=1")
        csp = headers["content-security-policy"]
        directives = {part.split(" ", 1)[0].strip(): part for part in csp.split(";")}
        self.assertNotIn("http", directives["default-src"])
        self.assertNotIn("https", directives["default-src"])
        self.assertIn("form-action 'none'", csp)

    def test_ipv6_hosts_are_bracketed_in_urls(self):
        with mock.patch.object(artifact_store, "HOST", "::1"), \
                mock.patch.dict(os.environ, {"AGENT_ARTIFACTS_PUBLIC_URL": "",
                                             "AGENT_ARTIFACTS_CONTENT_URL": ""}):
            self.assertEqual(artifact_store.public_base(),
                             f"http://[::1]:{artifact_store.PORT}")
            self.assertEqual(artifact_store.content_base(),
                             f"http://[::1]:{artifact_store.CONTENT_PORT}")

    # ------------------------------------------------------ #412 sessions

    def test_attach_ignores_a_client_supplied_role(self):
        artifact = self.publish(**{"as": "@pi-deepseek", "session": "s-origin"})
        status, attached = self.service.json(
            "POST", f"/v1/artifacts/{artifact['slug']}/attach",
            {"as": "@codex", "session": "s-codex", "role": "origin"})
        self.assertEqual(status, 201)
        self.assertEqual(attached["session"]["role"], "attached")
        _, sessions = self.service.json("GET", f"/v1/artifacts/{artifact['slug']}/sessions")
        self.assertEqual(sessions["origin"]["handle"], "@pi-deepseek")

    def test_heartbeat_cannot_borrow_another_handles_session(self):
        artifact = self.publish(**{"as": "@pi-deepseek", "session": "s-origin"})
        slug = artifact["slug"]
        self.service.json("POST", f"/v1/artifacts/{slug}/attach",
                          {"as": "@codex", "session": "s-codex"})
        self.expect(400, "POST", f"/v1/artifacts/{slug}/heartbeat",
                    {"as": "@pi-deepseek", "session": "s-codex"})
        _, sessions = self.service.json("GET", f"/v1/artifacts/{slug}/sessions")
        self.assertEqual([item["id"] for item in sessions["sessions"]
                          if item["handle"] == "@pi-deepseek"], ["s-origin"])

    def test_a_heartbeat_does_not_restamp_updated(self):
        artifact = self.publish()
        _, before = self.service.json("GET", f"/v1/artifacts/{artifact['slug']}")
        time.sleep(1.1)
        self.service.json("POST", f"/v1/artifacts/{artifact['slug']}/heartbeat",
                          {"as": "@codex", "session": "s-codex", "lease": 30})
        _, after = self.service.json("GET", f"/v1/artifacts/{artifact['slug']}")
        self.assertEqual(after["updated"], before["updated"])

    def test_detaching_an_idle_session_keeps_another_sessions_presence(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        slug = artifact["slug"]
        self.service.json("POST", f"/v1/artifacts/{slug}/heartbeat",
                          {"as": "@codex", "session": "s-live", "lease": 30})
        self.service.json("POST", f"/v1/artifacts/{slug}/attach",
                          {"as": "@codex", "session": "s-idle"})
        self.service.json("POST", f"/v1/artifacts/{slug}/detach", {"session": "s-idle"})
        _, sessions = self.service.json("GET", f"/v1/artifacts/{slug}/sessions")
        live = [item for item in sessions["sessions"] if item["id"] == "s-live"][0]
        self.assertTrue(live["live"])

    def test_a_legacy_record_without_sessions_keeps_its_origin_handle(self):
        artifact = self.publish(**{"as": "@pi-deepseek", "session": "s-origin"})
        path = os.path.join(self.service.dir, artifact["slug"], "artifact.json")
        with open(path, "r", encoding="utf-8") as handle:
            data = json.load(handle)
        data.pop("sessions", None)
        data.pop("presence", None)
        with open(path, "w", encoding="utf-8") as handle:
            json.dump(data, handle)
        _, sessions = self.service.json("GET", f"/v1/artifacts/{artifact['slug']}/sessions")
        self.assertEqual(sessions["handles"], ["@pi-deepseek"])
        self.assertEqual([item["id"] for item in sessions["sessions"]], ["s-origin"])

    def test_a_new_version_records_the_publishing_session(self):
        first = self.publish(**{"as": "@pi-deepseek", "session": "s-one"})
        status, second = self.service.json(
            "POST", "/v1/publish",
            {"html": PAGE, "title": "Quarterly review", "slug": first["slug"],
             "as": "@codex", "session": "s-two"})
        self.assertEqual(status, 201)
        self.assertEqual(second["session"], "s-two")
        _, shown = self.service.json("GET", f"/v1/artifacts/{first['slug']}")
        self.assertEqual(shown["versions"][1]["session"], "s-two")
        self.assertIn("s-two", [item["id"] for item in shown["sessions"]])

    # --------------------------------------------------------- #420 grammar

    def test_handles_that_a_mention_cannot_reach_are_rejected(self):
        for handle in ("@codex.", "@codex-", "@codex_"):
            body = self.expect(400, "POST", "/v1/publish",
                               {"html": PAGE, "as": handle})
            self.assertEqual(body["error"], "invalid_publish")

    def test_store_reply_rejects_a_non_string_body(self):
        artifact = self.publish()
        comment = self.comment(artifact["slug"])
        with self.assertRaises(ValueError):
            artifact_store.reply(comment["id"], 5)

    # --------------------------------------------------- #425 inbox/wait

    def test_a_wait_timeout_reports_the_renewed_presence(self):
        artifact = self.publish()
        _, before = self.service.json("GET", f"/v1/artifacts/{artifact['slug']}")
        time.sleep(1.1)
        _, body = self.service.json(
            "POST", f"/v1/artifacts/{artifact['slug']}/wait",
            {"as": "@codex", "wait": 1}, timeout=10)
        self.assertEqual(body["comments"], [])
        self.assertIsNotNone(body["presence"])
        self.assertEqual(body["presence"]["session"], body["session"])
        _, after = self.service.json("GET", f"/v1/artifacts/{artifact['slug']}")
        self.assertEqual(after["updated"], before["updated"])

    def test_all_never_steals_a_live_claim(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        slug = artifact["slug"]
        self.comment(slug, "@codex this is yours")
        claimed = json.loads(self.service.cli(
            "wait", slug, "--as", "@codex", "--timeout", "1", "--json"))
        self.assertEqual(len(claimed["comments"]), 1)
        other = json.loads(self.service.cli(
            "inbox", slug, "--as", "@pi-deepseek", "--all", "--json"))
        self.assertEqual(other["comments"], [], "a live claim is not handed out twice")



if __name__ == "__main__":
    unittest.main()
