"""Real stdio wire tests for the skill transport."""
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src"))
from mcp_skills import Catalog, EXTENSION, FILES, PREFIX, URI_ROOT, VERSION  # noqa: E402


def request(ident, method, params=None, modern=True):
    arguments = dict(params or {})
    if modern:
        arguments["_meta"] = {PREFIX + "protocolVersion": VERSION,
                              PREFIX + "clientCapabilities": {"extensions": {EXTENSION: {}}}}
    return {"jsonrpc": "2.0", "id": ident, "method": method, "params": arguments}


def private_cache():
    """A temporary XDG_CACHE_HOME so a server subprocess never touches the real notice cache."""
    return tempfile.TemporaryDirectory(prefix="agent-relay-mcp-cache-")


def wire(*messages, enabled=True, root=ROOT):
    with private_cache() as cache:
        env = {**os.environ, "XDG_CACHE_HOME": cache, "A2A_RELAY_AUTOSTART": "0"}
        if enabled is None:
            env.pop("AGENT_RELAY_MCP_SKILLS", None)
        else:
            env["AGENT_RELAY_MCP_SKILLS"] = "1" if enabled else "0"
        proc = subprocess.run(
            [sys.executable, str(root / "src" / "mcp_server.py")], cwd="/",
            env=env,
            input="".join(json.dumps(m) + "\n" for m in messages), text=True,
            capture_output=True, timeout=10, check=True)
    return {m["id"]: m for m in (json.loads(line) for line in proc.stdout.splitlines())}


class SkillsStdioTests(unittest.TestCase):
    def test_modern_discovery_manifest_and_every_read_match_the_bundled_source(self):
        output = wire(request(1, "server/discover"), request(2, "skills/list"),
                      request(3, "skills/get", {"uri": URI_ROOT + "SKILL.md"}),
                      request(4, "resources/list"), request(5, "resources/templates/list"),
                      *(request(10 + i, "resources/read", {"uri": URI_ROOT + p})
                        for i, p in enumerate(FILES)))
        discovery = output[1]["result"]
        self.assertEqual(discovery["supportedVersions"], [VERSION])
        self.assertEqual(discovery["capabilities"]["extensions"], {EXTENSION: {}})
        self.assertEqual(discovery["capabilities"]["resources"], {})
        self.assertEqual(discovery["_meta"][PREFIX + "serverInfo"]["name"], "agent-relay")
        self.assertEqual(discovery["resultType"], "complete")
        manifest, = output[2]["result"]["skills"]
        self.assertEqual(manifest, output[3]["result"]["skill"])
        self.assertEqual(manifest["frontmatter"]["name"], "agent-relay")
        self.assertTrue(manifest["frontmatter"]["description"].startswith("Delegate or orchestrate"))
        self.assertNotIn("\n", manifest["frontmatter"]["description"])
        self.assertEqual([m["uri"] for m in manifest["resources"]], [URI_ROOT + p for p in FILES])
        for i, (path, item) in enumerate(zip(FILES, manifest["resources"])):
            content, = output[10 + i]["result"]["contents"]
            raw = (ROOT / "skills" / "agent-relay" / path).read_bytes()
            self.assertEqual(content["text"].encode("utf-8"), raw)
            self.assertEqual(content["mimeType"], "text/markdown")
            self.assertEqual(item["size"], len(raw))
            self.assertEqual(item["digest"], "sha256:" + hashlib.sha256(raw).hexdigest())
        self.assertEqual(len(output[4]["result"]["resources"]), 4)
        self.assertEqual(output[5]["result"]["resourceTemplates"], [])
        for value in output.values():
            self.assertEqual(value["result"]["ttlMs"], 0)
            self.assertEqual(value["result"]["cacheScope"], "private")

    def test_default_and_opt_in_keep_legacy_tools(self):
        calls = [request(1, "initialize", modern=False), request(2, "tools/list", modern=False),
                 request(3, "ping", modern=False), request(4, "server/discover")]
        before, after = wire(*calls, enabled=False), wire(*calls)
        for i in range(1, 4):
            self.assertEqual(before[i], after[i])
        self.assertEqual(before[4]["error"]["code"], -32601)
        self.assertEqual(after[4]["result"]["supportedVersions"], [VERSION])
        self.assertEqual(wire(calls[3], enabled=None)[4]["result"]["supportedVersions"], [VERSION])
        modern = wire(request(1, "tools/list"))
        self.assertEqual(modern[1]["result"]["tools"], before[2]["result"]["tools"])

    def test_legacy_initialize_and_modern_discover_advertise_the_same_server(self):
        legacy, modern = request(1, "initialize", modern=False), request(2, "server/discover")
        output = wire(legacy, modern)
        legacy_info = output[1]["result"]["serverInfo"]
        modern_info = output[2]["result"]["_meta"][PREFIX + "serverInfo"]
        self.assertEqual(modern_info, legacy_info)
        self.assertEqual(legacy_info, wire(legacy, enabled=False)[1]["result"]["serverInfo"])

    def test_wire_identity_follows_installed_version_metadata(self):
        legacy, modern = request(1, "initialize", modern=False), request(2, "server/discover")
        with tempfile.TemporaryDirectory() as tmp:
            checkout = Path(tmp)
            shutil.copytree(ROOT / "src", checkout / "src")
            shutil.copytree(ROOT / "skills" / "agent-relay", checkout / "skills" / "agent-relay")
            (checkout / "pyproject.toml").write_text(
                '[project]\nname = "agent-relay"\nversion = "9.8.7"\n', encoding="utf-8")
            expected = {"name": "agent-relay", "version": "9.8.7"}
            output = wire(legacy, modern, root=checkout)
            self.assertEqual(output[1]["result"]["serverInfo"], expected)
            self.assertEqual(output[2]["result"]["_meta"][PREFIX + "serverInfo"], expected)
            disabled = wire(legacy, enabled=False, root=checkout)
            self.assertEqual(disabled[1]["result"]["serverInfo"], expected)

    def test_broken_install_answers_with_unknown_version_and_keeps_tools(self):
        cases = (("missing", None),
                 ("malformed", '[project]\nname = "agent-relay"\nversion = "not a version"\n'))
        for label, pyproject in cases:
            with self.subTest(pyproject=label), tempfile.TemporaryDirectory() as tmp:
                checkout = Path(tmp)
                shutil.copytree(ROOT / "src", checkout / "src")
                if pyproject is not None:
                    (checkout / "pyproject.toml").write_text(pyproject, encoding="utf-8")
                output = wire(request(1, "initialize", modern=False),
                              request(2, "tools/list", modern=False),
                              enabled=False, root=checkout)
                self.assertEqual(output[1]["result"]["serverInfo"],
                                 {"name": "agent-relay", "version": "unknown"})
                self.assertTrue(output[2]["result"]["tools"])

    def test_refuses_unknown_or_unpublished_uri_and_incomplete_modern_requests(self):
        uris = ("file:///etc/passwd", URI_ROOT + "scripts/setup.sh", URI_ROOT + "../SKILL.md",
                URI_ROOT + "%2e%2e/SKILL.md", URI_ROOT + "SKILL.md?other", URI_ROOT + "SKILL.md#section")
        calls = [request(i, "resources/read", {"uri": uri}) for i, uri in enumerate(uris)]
        calls.extend((request(10, "skills/get", {"uri": URI_ROOT + "references/api.md"}),
                      request(11, "resources/directory/read", {"uri": URI_ROOT}),
                      request(12, "skills/list", {"cursor": "unexpected"}),
                      request(13, "skills/get", {"uri": {}}),
                      request(14, "server/discover", modern=False),
                      request(15, "skills/list", modern=False)))
        unsupported = request(16, "server/discover")
        unsupported["params"]["_meta"][PREFIX + "protocolVersion"] = "2099-01-01"
        output = wire(*calls, unsupported)
        for i in (*range(len(uris)), 10, 12, 13, 14):
            self.assertEqual(output[i]["error"]["code"], -32602)
        for i in (11, 15):
            self.assertEqual(output[i]["error"]["code"], -32601)
        self.assertEqual(output[16]["error"]["code"], -32022)
        self.assertEqual(output[16]["error"]["data"]["supported"], [VERSION])

    def test_cancellation_suppresses_inflight_modern_response_but_not_legacy(self):
        for modern in (True, False):
            with self.subTest(modern=modern):
                self._cancel_slow_wire_request(modern)

    def _cancel_slow_wire_request(self, modern):
        started = threading.Event()
        release = threading.Event()

        class Fixture(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path != "/v1/agents":
                    self.send_error(404)
                    return
                started.set()
                release.wait(5)
                body = b'{"agents":[]}'
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_args):
                return

        with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server, private_cache() as cache:
            thread = threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True)
            thread.start()
            proc = subprocess.Popen(
                [sys.executable, str(ROOT / "src" / "mcp_server.py")], cwd="/",
                env={**os.environ, "XDG_CACHE_HOME": cache,
                     "AGENT_RELAY_MCP_SKILLS": "1", "A2A_RELAY_AUTOSTART": "0",
                     "AGENT_RELAY_URL": "http://127.0.0.1:" + str(server.server_port),
                     "AGENT_RELAY_TOKEN": "synthetic-test-auth"},
                text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=subprocess.PIPE)
            try:
                proc.stdin.write(json.dumps(request(1, "tools/call", {"name": "list_agents"}, modern)) + "\n")
                proc.stdin.flush()
                self.assertTrue(started.wait(4))
                if modern:
                    proc.stdin.write(json.dumps(request(1, "ping")) + "\n")
                    proc.stdin.flush()
                    duplicate = []
                    reader = threading.Thread(target=lambda: duplicate.append(proc.stdout.readline()), daemon=True)
                    reader.start()
                    reader.join(4)
                    self.assertFalse(reader.is_alive(), "duplicate request did not receive an error")
                    self.assertEqual(json.loads(duplicate[0])["error"]["code"], -32600)
                cancel = {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}}
                # Pipe ordering and a successful ping prove that the cancellation
                # reached the server before the deliberately blocked request finishes.
                proc.stdin.write(json.dumps(cancel) + "\n")
                proc.stdin.write(json.dumps(request(2, "ping", modern=modern)) + "\n")
                proc.stdin.flush()
                ready = []
                read = threading.Thread(target=lambda: ready.append(proc.stdout.readline()), daemon=True)
                read.start()
                read.join(4)
                self.assertFalse(read.is_alive(), "ping did not return while the fixture was paused")
                self.assertEqual(json.loads(ready[0])["id"], 2)
                release.set()
                stdout, stderr = proc.communicate(timeout=5)
                self.assertEqual(proc.returncode, 0, stderr)
                self.assertEqual([json.loads(line)["id"] for line in stdout.splitlines()],
                                 [] if modern else [1])
            finally:
                release.set()
                if proc.poll() is None:
                    proc.kill()
                    proc.communicate(timeout=5)
                server.shutdown()
                thread.join(5)

    def test_missing_catalog_reports_actionable_error_and_keeps_tools(self):
        with tempfile.TemporaryDirectory() as tmp, private_cache() as cache:
            checkout = Path(tmp)
            shutil.copytree(ROOT / "src", checkout / "src")
            proc = subprocess.run(
                [sys.executable, str(checkout / "src" / "mcp_server.py")],
                input=json.dumps(request(1, "server/discover")) + "\n" +
                      json.dumps(request(2, "tools/list")) + "\n",
                env={**os.environ, "AGENT_RELAY_MCP_SKILLS": "1", "XDG_CACHE_HOME": cache,
                     "A2A_RELAY_AUTOSTART": "0"}, text=True, capture_output=True, check=True)
            output = {item["id"]: item for item in map(json.loads, proc.stdout.splitlines())}
            self.assertNotIn("extensions", output[1]["result"]["capabilities"])
            self.assertTrue(output[2]["result"]["tools"])
            self.assertIn("skills catalog unavailable", proc.stderr)
            self.assertIn(str(checkout / "skills" / "agent-relay"), proc.stderr)
            self.assertIn("reinstall", proc.stderr)

    def test_catalog_is_snapshot_and_rejects_a_symlinked_resource(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = Path(tmp)
            shutil.copytree(ROOT / "skills" / "agent-relay", checkout / "skills" / "agent-relay")
            catalog = Catalog(checkout)
            path = checkout / "skills" / "agent-relay" / "references" / "api.md"
            uri = URI_ROOT + "references/api.md"
            old_text = catalog.text[uri]
            path.write_bytes(path.read_bytes() + b"\nIncremented.\n")
            self.assertEqual(catalog.text[uri], old_text)
            self.assertNotEqual(catalog.entry(), Catalog(checkout).entry())
            external = checkout / "private.txt"
            external.write_text("fictional outside data")
            path.unlink()
            try:
                path.symlink_to(external)
            except (OSError, NotImplementedError):
                self.skipTest("symlinks unavailable")
            with self.assertRaises(ValueError):
                Catalog(checkout)


if __name__ == "__main__":
    unittest.main()
