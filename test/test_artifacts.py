"""Artifact service tests: publish, versions, list, show, and origin split."""
from __future__ import annotations

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from urllib import error as urlerror
from urllib import request as urlrequest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PYTHON = sys.executable
SERVER = os.path.join(ROOT, "src", "artifact_server.py")
CLI = os.path.join(ROOT, "src", "artifact_cli.py")
SERVER_BIN = os.environ.get("ARTIFACT_SERVER_BIN")
CLI_BIN = os.environ.get("ARTIFACT_CLI_BIN")

PAGE = """<!doctype html>
<html><head><title>Demo</title></head>
<body><h1 id="headline">Quarterly review</h1>
<p class="lead" style="color: tomato">Numbers look flat.</p></body></html>
"""
PAGE_V2 = PAGE.replace("Numbers look flat.", "Numbers look better.")


def free_port(exclude=()):
    while True:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        if port not in exclude:
            return port


class Artifacts:
    """Runs src/artifact_server.py against a throwaway state directory."""

    def __init__(self):
        self.dir = tempfile.mkdtemp(prefix="agent-artifacts-")
        self.port = free_port()
        self.content_port = free_port(exclude=(self.port,))
        self.base = f"http://127.0.0.1:{self.port}"
        self.content = f"http://127.0.0.1:{self.content_port}"
        env = {**os.environ, "AGENT_ARTIFACTS_PORT": str(self.port),
               "AGENT_ARTIFACTS_CONTENT_PORT": str(self.content_port),
               "AGENT_ARTIFACTS_DIR": self.dir}
        for name in ("AGENT_ARTIFACTS_AS", "AGENT_ARTIFACTS_SESSION"):
            env.pop(name, None)
        server = [SERVER_BIN, "serve"] if SERVER_BIN else [PYTHON, SERVER]
        self.proc = subprocess.Popen(server, cwd=ROOT, env=env,
                                     stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        deadline = time.time() + 8
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(self.proc.stderr.read().decode())
            try:
                with urlrequest.urlopen(self.base + "/healthz", timeout=0.4) as response:
                    if response.status == 200:
                        return
            except Exception:  # noqa: BLE001
                time.sleep(0.05)
        raise RuntimeError("artifact server did not start")

    def stop(self):
        self.proc.terminate()
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        for stream in (self.proc.stdout, self.proc.stderr):
            if stream:
                stream.close()
        shutil.rmtree(self.dir, ignore_errors=True)

    def json(self, method, path, payload=None, timeout=15, client=True):
        data = None if payload is None else json.dumps(payload).encode()
        request = urlrequest.Request(self.base + path, data=data, method=method)
        if client:
            request.add_header("x-artifacts-client", "1")
        if data is not None:
            request.add_header("content-type", "application/json")
        with urlrequest.urlopen(request, timeout=timeout) as response:
            return response.status, json.loads(response.read().decode() or "{}")

    def text(self, path, timeout=15, content=False):
        root = self.content if content else self.base
        with urlrequest.urlopen(root + path, timeout=timeout) as response:
            return response.status, response.read().decode()

    def headers(self, path, timeout=15):
        with urlrequest.urlopen(self.content + path, timeout=timeout) as response:
            return response.status, response.headers

    def cli(self, *args, timeout=40):
        env = {**os.environ, "AGENT_ARTIFACTS_URL": self.base,
               "AGENT_ARTIFACTS_DIR": self.dir}
        for name in ("AGENT_ARTIFACTS_AS", "AGENT_ARTIFACTS_SESSION"):
            env.pop(name, None)
        cli = [CLI_BIN] if CLI_BIN else [PYTHON, CLI]
        result = subprocess.run([*cli, *args], cwd=ROOT, env=env,
                                capture_output=True, text=True, timeout=timeout)
        if result.returncode != 0:
            raise AssertionError(f"cli {args} failed: {result.stderr}")
        return result.stdout


class ArtifactTests(unittest.TestCase):
    def setUp(self):
        self.service = Artifacts()

    def tearDown(self):
        self.service.stop()

    def publish(self, html=PAGE, **extra):
        payload = {"html": html, "title": "Quarterly review", **extra}
        status, body = self.service.json("POST", "/v1/publish", payload)
        self.assertEqual(status, 201, body)
        return body

    def write_page(self, name, text):
        path = os.path.join(self.service.dir, name)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(text)
        return path

    # ---------------------------------------------------------------- basics

    def test_publishes_serves_and_versions_one_artifact(self):
        first = self.publish(**{"as": "@pi-deepseek"})
        self.assertEqual(first["version"], 1)
        self.assertTrue(first["slug"].startswith("quarterly-review"))
        self.assertEqual(first["origin"]["handle"], "@pi-deepseek")

        status, html = self.service.text(f"/a/{first['slug']}", content=True)
        self.assertEqual(status, 200)
        self.assertIn("Quarterly review", html)
        self.assertNotIn("overlay.js", html, "the plain page stays the stored bytes")

        second = self.publish(html=PAGE_V2, note="wording pass",
                              slug=first["slug"], **{"as": "@pi-deepseek"})
        self.assertEqual(second["version"], 2)
        _, artifact = self.service.json("GET", f"/v1/artifacts/{first['slug']}")
        self.assertEqual([item["n"] for item in artifact["versions"]], [1, 2])
        self.assertEqual(artifact["versions"][1]["note"], "wording pass")
        self.assertEqual(artifact["versions"][1]["by"], "@pi-deepseek")
        _, v1 = self.service.text(f"/a/{first['slug']}/raw?v=1", content=True)
        self.assertIn("Numbers look flat", v1)
        _, v2 = self.service.text(f"/a/{first['slug']}/raw?v=2", content=True)
        self.assertIn("Numbers look better", v2)

    def test_list_and_show_return_the_published_record(self):
        artifact = self.publish()
        status, listing = self.service.json("GET", "/v1/artifacts")
        self.assertEqual(status, 200)
        self.assertEqual([item["slug"] for item in listing["artifacts"]], [artifact["slug"]])
        entry = listing["artifacts"][0]
        self.assertEqual(entry["currentVersion"], 1)
        self.assertEqual(entry["handles"], [])
        self.assertTrue(entry["url"].endswith("/a/" + artifact["slug"]))

        status, shown = self.service.json("GET", f"/v1/artifacts/{artifact['slug']}")
        self.assertEqual(status, 200)
        self.assertEqual(shown["title"], "Quarterly review")
        self.assertEqual(shown["versions"][0]["n"], 1)

    def test_cli_publishes_lists_maps_and_shows(self):
        path = self.write_page("report.html", PAGE)
        first = json.loads(self.service.cli(
            "publish", path, "--title", "Quarterly review", "--as", "@codex", "--json"))
        self.assertEqual(first["version"], 1)
        self.assertEqual(first["origin"]["handle"], "@codex")

        listed = json.loads(self.service.cli("list", "--json"))
        self.assertEqual([item["slug"] for item in listed["artifacts"]], [first["slug"]])

        mapped = json.loads(self.service.cli("map", "--json"))
        self.assertEqual(mapped["artifacts"][0]["origin"]["handle"], "@codex")

        shown = json.loads(self.service.cli("show", first["slug"], "--json"))
        self.assertEqual(shown["currentVersion"], 1)
        self.assertEqual(shown["versions"][0]["bytes"], len(PAGE.encode()))

        second = json.loads(self.service.cli(
            "publish", path, "--slug", first["slug"], "--note", "second", "--json"))
        self.assertEqual(second["version"], 2)
        shown = json.loads(self.service.cli("show", first["slug"], "--json"))
        self.assertEqual([item["n"] for item in shown["versions"]], [1, 2])

    def test_slug_collision_gets_a_suffix(self):
        first = self.publish()
        second = self.publish()
        self.assertEqual(first["slug"], "quarterly-review")
        self.assertEqual(second["slug"], "quarterly-review-2")
        third = self.publish(title="Quarterly review")
        self.assertEqual(third["slug"], "quarterly-review-3")

    def test_index_page_links_each_artifact(self):
        artifact = self.publish()
        status, page = self.service.text("/")
        self.assertEqual(status, 200)
        self.assertIn("Quarterly review", page)
        self.assertIn(f'href="/a/{artifact["slug"]}"', page)
        status, followed = self.service.text(f"/a/{artifact['slug']}")
        self.assertEqual(status, 200)
        self.assertIn("Quarterly review", followed)

    # --------------------------------------------------------- origin and CSP

    def test_artifact_origin_is_a_different_port_and_allows_inline_styles(self):
        artifact = self.publish()
        raw = urlrequest.urlsplit(artifact["raw"])
        self.assertEqual(raw.port, self.service.content_port)
        self.assertNotEqual(raw.port, self.service.port)
        self.assertEqual(artifact["rawBase"], self.service.content + "/a/" + artifact["slug"])

        status, headers = self.service.headers(f"/a/{artifact['slug']}/raw?v=1")
        self.assertEqual(status, 200)
        csp = headers.get("content-security-policy") or ""
        self.assertIn("style-src 'self' 'unsafe-inline'", csp)
        self.assertIn("script-src 'self'", csp)
        self.assertIn("connect-src 'none'", csp)

        class NoRedirect(urlrequest.HTTPRedirectHandler):
            def redirect_request(self, *args, **kwargs):
                return None

        opener = urlrequest.build_opener(NoRedirect)
        with self.assertRaises(urlerror.HTTPError) as caught:
            opener.open(self.service.base + f"/a/{artifact['slug']}/raw", timeout=10)
        self.assertEqual(caught.exception.code, 302)
        self.assertTrue(caught.exception.headers["location"].startswith(self.service.content))

    def test_review_page_is_served_on_the_api_origin(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        slug = artifact["slug"]
        status, page = self.service.text(f"/a/{slug}")
        self.assertEqual(status, 200)
        self.assertIn("Quarterly review", page)
        self.assertIn(f'data-slug="{slug}"', page)
        self.assertIn(f'src="{self.service.content}/a/{slug}?review=1"', page)
        self.assertIn('sandbox="allow-scripts allow-same-origin', page)
        # The shell must not carry the artifact's own bytes.
        self.assertNotIn("Numbers look flat.", page)

    def test_review_page_csp_allows_only_its_own_inline_code(self):
        artifact = self.publish()
        request = urlrequest.Request(self.service.base + f"/a/{artifact['slug']}")
        with urlrequest.urlopen(request, timeout=10) as response:
            self.assertEqual(response.status, 200)
            self.assertIn("text/html", response.headers["content-type"])
            csp = response.headers["content-security-policy"]
        self.assertTrue(csp.startswith("default-src 'none'"))
        self.assertIn("style-src 'unsafe-inline'", csp)
        self.assertIn("script-src 'unsafe-inline'", csp)
        self.assertIn(f"frame-src {self.service.content}", csp)
        self.assertIn("connect-src 'self'", csp)
        self.assertNotIn("https:", csp)
        self.assertNotIn("*", csp)

    # --------------------------------------------------------------- overlay

    def test_overlay_script_is_served_on_the_content_origin(self):
        status, headers = self.service.headers("/_artifacts/overlay.js")
        self.assertEqual(status, 200)
        self.assertIn("javascript", headers.get("content-type") or "")
        _, script = self.service.text("/_artifacts/overlay.js", content=True)
        self.assertIn("postMessage", script)
        self.assertIn('type: "pick"', script)
        self.assertIn("anchor", script)
        self.assertNotIn("fetch(", script, "the artifact page never writes state")
        self.assertNotIn("<script", script)

    def test_review_page_injects_the_overlay_and_the_plain_page_is_bare(self):
        artifact = self.publish()
        slug = artifact["slug"]

        status, bare = self.service.text(f"/a/{slug}", content=True)
        self.assertEqual(status, 200)
        self.assertNotIn("overlay.js", bare)
        self.assertIn("Numbers look flat.", bare)

        status, review = self.service.text(f"/a/{slug}?review=1", content=True)
        self.assertEqual(status, 200)
        self.assertIn("Numbers look flat.", review)
        self.assertEqual(review.count('src="/_artifacts/overlay.js"'), 1)
        self.assertIn(f'data-slug="{slug}"', review)
        self.assertIn('data-version="1"', review)
        self.assertIn(f'data-parent="{self.service.base}"', review)
        self.assertLess(review.index("/overlay.js"), review.index("</body>"))

        status, raw = self.service.text(f"/a/{slug}/raw?v=1", content=True)
        self.assertEqual(status, 200)
        self.assertNotIn("overlay.js", raw)

    def test_overlay_injection_preserves_the_body_and_never_duplicates(self):
        artifact = self.publish()
        slug = artifact["slug"]
        _, first = self.service.text(f"/a/{slug}?review=1", content=True)

        # Publishing the already-injected page must still yield one overlay.
        self.publish(html=first, slug=slug)
        _, second = self.service.text(f"/a/{slug}?review=1", content=True)
        self.assertEqual(second.count('src="/_artifacts/overlay.js"'), 1)
        self.assertEqual(second.count("</body>"), 1)
        self.assertIn("Numbers look flat.", second)

    def test_head_is_answered_on_both_origins(self):
        for url in (self.service.base + "/healthz",
                    self.service.content + "/_artifacts/overlay.js"):
            request = urlrequest.Request(url, method="HEAD")
            with urlrequest.urlopen(request, timeout=5) as response:
                self.assertEqual(response.status, 200)
                self.assertEqual(response.read(), b"", "HEAD carries no body")

    def test_content_origin_rejects_writes(self):
        artifact = self.publish()
        request = urlrequest.Request(
            self.service.content + f"/v1/artifacts/{artifact['slug']}/comments",
            data=json.dumps({"body": "Tighten this"}).encode(), method="POST")
        request.add_header("x-artifacts-client", "1")
        request.add_header("content-type", "application/json")
        with self.assertRaises(urlerror.HTTPError) as caught:
            urlrequest.urlopen(request, timeout=10)
        self.assertIn(caught.exception.code, (404, 405))
        caught.exception.close()

        _, listing = self.service.json(
            "GET", f"/v1/artifacts/{artifact['slug']}/comments")
        self.assertEqual(listing["count"], 0)

    # --------------------------------------------------------------- sessions

    def test_publish_attaches_the_origin_session(self):
        artifact = self.publish(**{"as": "@pi-deepseek", "session": "s-origin"})
        self.assertEqual(artifact["session"], "s-origin")
        _, listing = self.service.json("GET", "/v1/artifacts")
        entry = listing["artifacts"][0]
        self.assertEqual(entry["handles"], ["@pi-deepseek"])
        self.assertEqual([item["id"] for item in entry["sessions"]], ["s-origin"])
        self.assertEqual(entry["sessions"][0]["role"], "origin")
        self.assertFalse(entry["sessions"][0]["live"])

    def test_attach_is_idempotent_per_session(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        path = f"/v1/artifacts/{artifact['slug']}/attach"
        status, first = self.service.json("POST", path, {"as": "@codex", "session": "s-codex"})
        self.assertEqual(status, 201)
        self.assertEqual(first["session"]["handle"], "@codex")
        self.assertEqual(len(first["sessions"]), 2)

        status, again = self.service.json("POST", path, {"as": "@codex", "session": "s-codex"})
        self.assertEqual(status, 201)
        self.assertEqual(len(again["sessions"]), 2, "same session does not pile up")

        _, reloaded = self.service.json("GET", f"/v1/artifacts/{artifact['slug']}/sessions")
        self.assertEqual(reloaded["handles"], ["@pi-deepseek", "@codex"])
        self.assertEqual(reloaded["origin"]["handle"], "@pi-deepseek")

        with self.assertRaises(urlerror.HTTPError) as caught:
            self.service.json("POST", path, {"as": "@other", "session": "s-codex"})
        self.assertEqual(caught.exception.code, 400)
        caught.exception.close()

    def test_attach_without_session_reuses_the_handle_session(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        path = f"/v1/artifacts/{artifact['slug']}/attach"
        _, first = self.service.json("POST", path, {"as": "@codex"})
        _, second = self.service.json("POST", path, {"as": "@codex"})
        self.assertEqual(first["session"]["id"], second["session"]["id"])
        self.assertEqual(len(second["sessions"]), 2)

    def test_detach_removes_only_the_named_session(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        slug = artifact["slug"]
        self.service.json("POST", f"/v1/artifacts/{slug}/attach",
                          {"as": "@codex", "session": "s-codex"})
        status, result = self.service.json(
            "POST", f"/v1/artifacts/{slug}/detach", {"session": "s-codex"})
        self.assertEqual(status, 200)
        self.assertEqual([item["id"] for item in result["detached"]], ["s-codex"])
        self.assertEqual([item["handle"] for item in result["sessions"]], ["@pi-deepseek"])

        with self.assertRaises(urlerror.HTTPError) as caught:
            self.service.json("POST", f"/v1/artifacts/{slug}/detach", {"session": "s-codex"})
        self.assertEqual(caught.exception.code, 404)
        caught.exception.close()

        with self.assertRaises(urlerror.HTTPError) as caught:
            self.service.json("POST", f"/v1/artifacts/{slug}/detach", {})
        self.assertEqual(caught.exception.code, 404)
        caught.exception.close()

    def test_heartbeat_marks_live_then_expires(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        slug = artifact["slug"]
        status, beat = self.service.json(
            "POST", f"/v1/artifacts/{slug}/heartbeat",
            {"as": "@codex", "session": "s-codex", "lease": 2})
        self.assertEqual(status, 200)
        self.assertEqual(beat["presence"]["session"], "s-codex")
        self.assertEqual(beat["presence"]["seconds"], 2)
        codex = [item for item in beat["sessions"] if item["handle"] == "@codex"][0]
        self.assertTrue(codex["live"])

        _, live = self.service.json("GET", f"/v1/artifacts/{slug}/sessions")
        active = [item for item in live["sessions"] if item["handle"] == "@codex"][0]
        self.assertTrue(active["live"])
        self.assertGreater(active["leaseLeft"], 0)

        time.sleep(2.2)
        _, expired = self.service.json("GET", f"/v1/artifacts/{slug}/sessions")
        idle = [item for item in expired["sessions"] if item["handle"] == "@codex"][0]
        self.assertFalse(idle["live"])
        self.assertEqual(idle["leaseLeft"], 0)

    def test_cli_attaches_lists_and_detaches(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        slug = artifact["slug"]

        attached = json.loads(self.service.cli(
            "attach", slug, "--as", "@codex", "--lease", "30", "--json"))
        self.assertEqual(attached["session"]["handle"], "@codex")
        self.assertTrue(attached["session"]["id"])
        self.assertTrue(attached["presence"]["leaseUntil"] > time.time())

        reused = json.loads(self.service.cli("attach", slug, "--as", "@codex", "--json"))
        self.assertEqual(reused["session"]["id"], attached["session"]["id"])
        fresh = json.loads(self.service.cli(
            "attach", slug, "--as", "@codex", "--new", "--json"))
        self.assertNotEqual(fresh["session"]["id"], attached["session"]["id"])

        listed = json.loads(self.service.cli("sessions", slug, "--json"))
        self.assertEqual(listed["handles"], ["@pi-deepseek", "@codex"])
        self.assertEqual(sum(item["live"] for item in listed["sessions"]), 1)
        self.assertEqual(len(listed["sessions"]), 3, "two sessions for @codex")

        text = self.service.cli("sessions", slug)
        self.assertIn("@codex", text)
        self.assertIn("active", text)

        detached = json.loads(self.service.cli(
            "detach", slug, "--as", "@codex", "--session", fresh["session"]["id"], "--json"))
        self.assertEqual([item["id"] for item in detached["detached"]], [fresh["session"]["id"]])

        detached = json.loads(self.service.cli(
            "detach", slug, "--as", "@codex", "--session", attached["session"]["id"], "--json"))
        self.assertEqual([item["handle"] for item in detached["sessions"]], ["@pi-deepseek"])

    def test_unknown_artifact_cannot_be_attached(self):
        with self.assertRaises(urlerror.HTTPError) as caught:
            self.service.json("POST", "/v1/artifacts/missing/attach", {"as": "@codex"})
        self.assertEqual(caught.exception.code, 404)
        caught.exception.close()
        with self.assertRaises(urlerror.HTTPError) as caught:
            self.service.json("GET", "/v1/artifacts/missing/sessions")
        self.assertEqual(caught.exception.code, 404)
        caught.exception.close()

    # ---------------------------------------------------------------- comments

    def comment(self, slug, body="Tighten this", **extra):
        status, comment = self.service.json(
            "POST", f"/v1/artifacts/{slug}/comments", {"body": body, **extra})
        self.assertEqual(status, 201, comment)
        return comment

    def test_comment_keeps_element_anchor_and_goes_to_the_publisher(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        anchor = {"selector": "#headline", "quote": "Quarterly review", "x": 0.25, "y": 0.8}
        comment = self.comment(artifact["slug"], anchor=anchor)
        self.assertEqual(comment["version"], 1)
        self.assertEqual(comment["seq"], 1)
        self.assertEqual(comment["status"], "open")
        self.assertEqual(comment["author"], "@owner")
        self.assertEqual(comment["anchor"], anchor)
        self.assertEqual(comment["to"], ["@pi-deepseek"])
        self.assertEqual(comment["delivery"][0]["state"], "waiting")
        self.assertFalse(comment["delivery"][0]["live"])

        _, listing = self.service.json("GET", f"/v1/artifacts/{artifact['slug']}/comments")
        self.assertEqual(listing["count"], 1)
        self.assertEqual(listing["comments"][0], comment)

        second = self.comment(artifact["slug"], "Second note", version=99)
        self.assertEqual(second["version"], 1, "an unknown version falls back to current")
        self.assertEqual(second["seq"], 2)
        _, listing = self.service.json("GET", f"/v1/artifacts/{artifact['slug']}/comments?since=1")
        self.assertEqual([item["id"] for item in listing["comments"]], [second["id"]])

        _, summary = self.service.json("GET", f"/v1/artifacts/{artifact['slug']}")
        self.assertEqual(summary["openComments"], 2)
        self.assertEqual(summary["totalComments"], 2)

        with self.assertRaises(urlerror.HTTPError) as caught:
            self.service.json("POST", "/v1/artifacts/missing/comments", {"body": "hi"})
        self.assertEqual(caught.exception.code, 404)
        caught.exception.close()
        with self.assertRaises(urlerror.HTTPError) as caught:
            self.service.json("POST", f"/v1/artifacts/{artifact['slug']}/comments", {"body": " "})
        self.assertEqual(caught.exception.code, 400)
        caught.exception.close()

    def test_mentions_route_to_named_agents_and_show_live_delivery(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        slug = artifact["slug"]
        self.service.json("POST", f"/v1/artifacts/{slug}/heartbeat",
                          {"as": "@codex", "session": "s-codex", "lease": 30})

        named = self.comment(slug, "Please look at @Codex, not @owner")
        self.assertEqual(named["to"], ["@codex"])
        self.assertEqual(named["delivery"][0]["state"], "queued")
        self.assertTrue(named["delivery"][0]["live"])

        explicit = self.comment(slug, "loop in @codex",
                                to=["@other", "@other", "@codex"])
        self.assertEqual(explicit["to"], ["@other", "@codex"])
        states = {item["handle"]: item["state"] for item in explicit["delivery"]}
        self.assertEqual(states, {"@other": "waiting", "@codex": "queued"})

    def test_thread_reply_reaches_inbox_once_and_can_be_resolved(self):
        slug = self.publish(**{"as": "@codex"})["slug"]
        comment = self.comment(slug, "Review", to=["@codex"])
        cid = comment["id"]

        def inbox():
            return json.loads(self.service.cli(
                "inbox", slug, "--as", "@codex", "--json"))["comments"]

        self.assertEqual([c["id"] for c in inbox()], [cid])
        self.assertEqual(inbox(), [])
        status, reply = self.service.json("POST", f"/v1/comments/{cid}/reply",
                                          {"author": "@owner", "body": "Follow-up"})
        self.assertEqual(status, 200)
        items = inbox()
        self.assertEqual([c["id"] for c in items], [cid])
        self.assertEqual(items[0]["replies"][-1]["id"], reply["id"])
        self.assertEqual(inbox(), [])
        thread = items[0]["id"]
        status, _ = self.service.json("POST", f"/v1/comments/{thread}/reply",
                                      {"author": "@codex", "body": "Fixed"})
        self.assertEqual(status, 200)
        self.assertEqual(inbox(), [])
        status, closed = self.service.json("POST", f"/v1/comments/{thread}/status",
                                           {"status": "resolved", "author": "@codex"})
        self.assertEqual(status, 200)
        self.assertEqual(closed["id"], cid)
        self.assertEqual([r["body"] for r in closed["replies"]], ["Follow-up", "Fixed"])
        self.assertEqual(inbox(), [])

    def test_reply_and_status_transitions(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        slug = artifact["slug"]
        comment = self.comment(slug)

        status, reply = self.service.json(
            "POST", f"/v1/comments/{comment['id']}/reply",
            {"body": "Done in v2", "author": "@pi-deepseek"})
        self.assertEqual(status, 200)
        self.assertEqual(reply["author"], "@pi-deepseek")
        self.assertTrue(reply["id"].startswith("r"))

        status, resolved = self.service.json(
            "POST", f"/v1/comments/{comment['id']}/status",
            {"status": "resolved", "author": "@owner"})
        self.assertEqual(status, 200)
        self.assertEqual(resolved["status"], "resolved")
        self.assertEqual(resolved["resolvedBy"], "@owner")
        self.assertEqual(resolved["delivery"][0]["state"], "resolved")
        self.assertEqual(resolved["replies"][0]["body"], "Done in v2")

        _, opened = self.service.json("GET", f"/v1/artifacts/{slug}/comments?open=1")
        self.assertEqual(opened["comments"], [])

        status, reopened = self.service.json(
            "POST", f"/v1/comments/{comment['id']}/status", {"status": "open"})
        self.assertEqual(status, 200)
        self.assertEqual(reopened["status"], "open")
        self.assertIsNone(reopened["resolvedBy"])
        self.assertIsNone(reopened["resolvedAt"])

        for path, payload, code in (
                (f"/v1/comments/{comment['id']}/reply", {"body": ""}, 400),
                (f"/v1/comments/{comment['id']}/status", {"status": "closed"}, 400),
                ("/v1/comments/missing/reply", {"body": "hi"}, 404),
                ("/v1/comments/missing/status", {"status": "resolved"}, 404),
                (f"/v1/comments/{comment['id']}/release", {}, 400)):
            with self.assertRaises(urlerror.HTTPError) as caught:
                self.service.json("POST", path, payload)
            self.assertEqual(caught.exception.code, code, path)
            caught.exception.close()
        # `release` is safe to retry: no claim for the handle is a no-op.
        status, released = self.service.json(
            "POST", f"/v1/comments/{comment['id']}/release", {"author": "@nobody"})
        self.assertEqual(status, 200)
        self.assertEqual(released["id"], comment["id"])

    def test_cli_comments_replies_resolves_and_removes(self):
        path = self.write_page("report.html", PAGE)
        artifact = json.loads(self.service.cli(
            "publish", path, "--title", "Quarterly review", "--as", "@pi-deepseek", "--json"))
        slug = artifact["slug"]
        anchor = {"selector": "#headline", "quote": "Quarterly review"}
        comment = self.comment(slug, "Tighten this", anchor=anchor)
        second = self.comment(slug, "And this", anchor={"selector": ".lead"})

        human = self.service.cli("comments", slug)
        self.assertIn(f"[{comment['id']}]", human)
        self.assertIn("on: Quarterly review", human)
        self.assertIn("at: #headline", human)
        self.assertIn("Tighten this", human)

        listed = json.loads(self.service.cli("comments", slug, "--json"))
        self.assertEqual(listed["count"], 2)
        self.assertEqual(listed["comments"][0]["anchor"],
                         {**anchor, "x": 0.5, "y": 0.5})
        since = json.loads(self.service.cli("comments", slug, "--since", "1", "--json"))
        self.assertEqual([item["id"] for item in since["comments"]], [second["id"]])

        replied = json.loads(self.service.cli(
            "reply", comment["id"], "Done in v2", "--as", "@pi-deepseek", "--json"))
        self.assertEqual(replied["body"], "Done in v2")
        self.assertEqual(replied["author"], "@pi-deepseek")

        resolved = json.loads(self.service.cli(
            "resolve", comment["id"], "--as", "@owner", "--json"))
        self.assertEqual(resolved["status"], "resolved")
        self.assertEqual(self.service.cli("reopen", comment["id"]).strip(),
                         f"{comment['id']}: open")

        removed = json.loads(self.service.cli("rm", slug, "--json"))
        self.assertEqual(removed, {"deleted": slug})
        with self.assertRaises(urlerror.HTTPError) as caught:
            self.service.json("GET", f"/v1/artifacts/{slug}")
        self.assertEqual(caught.exception.code, 404)
        caught.exception.close()

    def test_delete_without_the_client_header_is_rejected(self):
        artifact = self.publish()
        slug = artifact["slug"]

        with self.assertRaises(urlerror.HTTPError) as caught:
            self.service.json("DELETE", f"/v1/artifacts/{slug}", client=False)
        self.assertEqual(caught.exception.code, 400)
        body = json.loads(caught.exception.read().decode())
        caught.exception.close()
        self.assertEqual(body["error"], "missing_client_header")

        status, still_there = self.service.json("GET", f"/v1/artifacts/{slug}")
        self.assertEqual((status, still_there["slug"]), (200, slug),
                         "a rejected DELETE leaves the artifact in place")

        self.assertEqual(self.service.json("DELETE", f"/v1/artifacts/{slug}"),
                         (200, {"deleted": slug}))

    # ------------------------------------------------------------ pull delivery

    def test_an_addressed_comment_waits_for_an_absent_agent(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        slug = artifact["slug"]
        comment = self.comment(slug, "@codex this is yours when you are back")

        _, mine = self.service.json("POST", f"/v1/artifacts/{slug}/wait",
                                    {"as": "@pi-deepseek"})
        self.assertEqual(mine["comments"], [], "another agent's comment is not delivered")
        _, listing = self.service.json("GET", f"/v1/artifacts/{slug}/comments")
        state = listing["comments"][0]["delivery"][0]
        self.assertEqual((state["handle"], state["state"], state["live"]),
                         ("@codex", "waiting", False), "absent agents keep their comments queued")

        _, theirs = self.service.json("POST", f"/v1/artifacts/{slug}/wait",
                                      {"as": "@codex", "session": "s-codex"})
        self.assertEqual([item["id"] for item in theirs["comments"]], [comment["id"]])
        self.assertEqual(theirs["session"], "s-codex")
        self.assertEqual(theirs["comments"][0]["delivery"][0]["state"], "claimed")
        self.assertIsNotNone(theirs["presence"])

        _, again = self.service.json("POST", f"/v1/artifacts/{slug}/wait", {"as": "@codex"})
        self.assertEqual(again["comments"], [], "a live claim is not handed out twice")

    def test_a_wait_returns_when_an_addressed_comment_arrives(self):
        artifact = self.publish(**{"as": "@codex"})
        slug = artifact["slug"]
        result = {}

        def waiter():
            result["status"], result["body"] = self.service.json(
                "POST", f"/v1/artifacts/{slug}/wait",
                {"as": "@codex", "wait": 3}, timeout=10)

        thread = threading.Thread(target=waiter)
        thread.start()
        time.sleep(0.5)
        comment = self.comment(slug, "Please check the table")
        thread.join(timeout=8)
        self.assertFalse(thread.is_alive(), "the long poll should end on delivery")
        self.assertEqual(result["status"], 200)
        self.assertEqual([item["id"] for item in result["body"]["comments"]], [comment["id"]])

    def test_a_claim_is_leased_and_redelivered_after_it_expires(self):
        artifact = self.publish(**{"as": "@codex"})
        slug = artifact["slug"]
        comment = self.comment(slug, "Fix this")

        _, first = self.service.json("POST", f"/v1/artifacts/{slug}/wait",
                                     {"as": "@codex", "lease": 2})
        self.assertEqual([item["id"] for item in first["comments"]], [comment["id"]])
        time.sleep(2.2)
        _, listing = self.service.json("GET", f"/v1/artifacts/{slug}/comments")
        self.assertEqual(listing["comments"][0]["delivery"][0]["state"], "waiting",
                         "an expired claim is no longer a delivery")

        _, again = self.service.json("POST", f"/v1/artifacts/{slug}/wait",
                                     {"as": "@codex", "lease": 2})
        self.assertEqual([item["id"] for item in again["comments"]], [comment["id"]],
                         "the comment is redeliverable once its lease passed")

    def test_all_bypasses_the_open_only_inbox_filter(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        slug = artifact["slug"]
        mine = self.comment(slug, "Mine to keep")
        other = self.comment(slug, "@codex yours when you can")
        self.service.json("POST", f"/v1/comments/{mine['id']}/status", {"status": "resolved"})

        _, open_mine = self.service.json("GET", f"/v1/artifacts/{slug}/inbox?as=@pi-deepseek")
        self.assertEqual(open_mine["comments"], [],
                         "resolved threads and other agents' comments are filtered")

        _, everything = self.service.json("GET",
                                          f"/v1/artifacts/{slug}/inbox?as=@pi-deepseek&all=1")
        self.assertEqual([item["id"] for item in everything["comments"]],
                         [mine["id"], other["id"]])

        claimed = json.loads(self.service.cli(
            "inbox", slug, "--as", "@pi-deepseek", "--all", "--json"))
        self.assertEqual([item["id"] for item in claimed["comments"]], [other["id"]],
                         "--all claims other agents' open comments, never resolved ones")

    def test_cli_inbox_claims_and_wait_times_out_in_the_original_shapes(self):
        path = self.write_page("report.html", PAGE)
        artifact = json.loads(self.service.cli(
            "publish", path, "--as", "@pi-deepseek", "--json"))
        slug = artifact["slug"]
        comment = self.comment(slug, "Tighten this")

        claimed = json.loads(self.service.cli(
            "inbox", slug, "--as", "@pi-deepseek", "--json"))
        self.assertEqual(claimed["slug"], slug)
        self.assertEqual(claimed["handle"], "@pi-deepseek")
        self.assertEqual([item["id"] for item in claimed["comments"]], [comment["id"]])
        self.assertIn("session", claimed)
        self.assertIn("presence", claimed)
        self.assertIn("no new comments for @pi-deepseek",
                      self.service.cli("inbox", slug, "--as", "@pi-deepseek"))

        waited = self.service.cli("wait", slug, "--as", "@codex", "--timeout", "1")
        self.assertIn(f"no comments for @codex on {slug} within 1s", waited)

        second = self.comment(slug, "@codex please look")
        arrived = json.loads(self.service.cli(
            "wait", slug, "--as", "@codex", "--timeout", "2", "--json"))
        self.assertEqual([item["id"] for item in arrived["comments"]], [second["id"]])

    # -------------------------------------------------------------- validation


    def test_a_released_claim_is_delivered_again(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        slug = artifact["slug"]
        comment = self.comment(slug, "@codex this is yours")
        first = json.loads(self.service.cli(
            "wait", slug, "--as", "@codex", "--timeout", "1", "--json"))
        self.assertEqual([item["id"] for item in first["comments"]], [comment["id"]])
        second = json.loads(self.service.cli(
            "wait", slug, "--as", "@codex", "--timeout", "1", "--json"))
        self.assertEqual(second["comments"], [])
        released = json.loads(self.service.cli(
            "release", comment["id"], "--as", "@codex", "--json"))
        self.assertEqual(released["id"], comment["id"])
        again = json.loads(self.service.cli(
            "wait", slug, "--as", "@codex", "--timeout", "1", "--json"))
        self.assertEqual([item["id"] for item in again["comments"]], [comment["id"]])

    def test_publish_and_read_reject_bad_input(self):
        for payload in ({"html": ""}, {"html": PAGE, "slug": "Not A Slug"},
                        {"html": PAGE, "as": "bad handle!"}):
            with self.assertRaises(urlerror.HTTPError) as caught:
                self.service.json("POST", "/v1/publish", payload)
            self.assertEqual(caught.exception.code, 400)
            caught.exception.close()

        _, listing = self.service.json("GET", "/v1/artifacts")
        self.assertEqual(listing["artifacts"], [], "a rejected publish leaves no artifact")

        with self.assertRaises(urlerror.HTTPError) as caught:
            self.service.json("GET", "/v1/artifacts/missing")
        self.assertEqual(caught.exception.code, 404)
        caught.exception.close()

        artifact = self.publish()
        with self.assertRaises(urlerror.HTTPError) as caught:
            self.service.text(f"/a/{artifact['slug']}/raw?v=99", content=True)
        self.assertEqual(caught.exception.code, 404)
        caught.exception.close()

    def test_comment_post_without_the_client_header_is_rejected(self):
        artifact = self.publish()
        slug = artifact["slug"]
        request = urlrequest.Request(self.service.base + f"/v1/artifacts/{slug}/comments",
                                     data=json.dumps({"body": "hi"}).encode(), method="POST")
        request.add_header("content-type", "application/json")
        with self.assertRaises(urlerror.HTTPError) as caught:
            urlrequest.urlopen(request, timeout=10)
        self.assertEqual(caught.exception.code, 400)
        caught.exception.close()
        _, listing = self.service.json("GET", f"/v1/artifacts/{slug}/comments")
        self.assertEqual(listing["count"], 0)

    def test_mention_stops_at_sentence_punctuation(self):
        artifact = self.publish(**{"as": "@pi-deepseek"})
        comment = self.comment(artifact["slug"], "cc @alice. Thanks")
        self.assertEqual(comment["to"], ["@alice"])


if __name__ == "__main__":
    unittest.main()
