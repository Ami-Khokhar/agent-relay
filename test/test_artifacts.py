"""Artifact service tests: publish, versions, list, show, and origin split."""
from __future__ import annotations

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from urllib import error as urlerror
from urllib import request as urlrequest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PYTHON = sys.executable
SERVER = os.path.join(ROOT, "src", "artifact_server.py")
CLI = os.path.join(ROOT, "src", "artifact_cli.py")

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
        self.proc = subprocess.Popen([PYTHON, SERVER], cwd=ROOT, env=env,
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

    def json(self, method, path, payload=None, timeout=15):
        data = None if payload is None else json.dumps(payload).encode()
        request = urlrequest.Request(self.base + path, data=data, method=method)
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
        result = subprocess.run([PYTHON, CLI, *args], cwd=ROOT, env=env,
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
        self.assertNotIn("data-slug=", html, "the overlay belongs to a later slice")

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
            opener.open(self.service.base + f"/a/{artifact['slug']}", timeout=10)
        self.assertEqual(caught.exception.code, 302)
        self.assertTrue(caught.exception.headers["location"].startswith(self.service.content))

    # -------------------------------------------------------------- validation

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


if __name__ == "__main__":
    unittest.main()
