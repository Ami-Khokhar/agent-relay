import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time
import unittest
from urllib.parse import urlsplit


PROBE = Path(__file__).resolve().parents[1] / "scripts" / "funnel_mcp_probe.py"
KEY = "fixture-only-generated-for-tests"


class FunnelProbeTests(unittest.TestCase):
    def setUp(self):
        self.process = subprocess.Popen(
            [sys.executable, str(PROBE), "--port", "0", "--public-host", "mac.example.ts.net"],
            env={**os.environ, "RELAY_PROBE_KEY": KEY},
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        self.addCleanup(self.stop_probe)
        line = self.process.stdout.readline()
        self.assertTrue(line.startswith("Probe listening on http://127.0.0.1:"))
        self.port = urlsplit(line.split()[-1]).port

    def stop_probe(self):
        self.process.terminate()
        self.process.communicate(timeout=5)

    def request(self, verb, path="/mcp", body=None, headers=None):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=6)
        try:
            conn.request(verb, path, body, headers or {})
            response = conn.getresponse()
            return response.status, response.read()
        finally:
            conn.close()

    def request_with_headers(self, verb, headers=None):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=6)
        try:
            conn.request(verb, "/mcp", headers=headers or {})
            response = conn.getresponse()
            return response.status, response.getheader("Server")
        finally:
            conn.close()

    def rpc(self, method, params=None, **overrides):
        message = {"jsonrpc": "2.0", "method": method, "id": 7}
        if params is not None:
            message["params"] = params
        return self.request("POST", body=json.dumps(message), headers={
            "Authorization": f"Bearer {KEY}",
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
            **overrides,
        })

    def test_initialize_list_and_call_constant_tool(self):
        status, body = self.rpc("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "probe-test", "version": "1"},
        })
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body)["result"]["protocolVersion"], "2025-06-18")
        self.assert_initialized_notification()
        status, body = self.rpc("tools/list")
        self.assertEqual(status, 200)
        self.assertEqual([t["name"] for t in json.loads(body)["result"]["tools"]],
                         ["reachability_probe"])
        status, body = self.rpc("tools/call", {"name": "reachability_probe"})
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body)["result"]["content"][0]["text"],
                         "relay-funnel-probe: ok")

    def test_cli_refuses_startup_without_a_probe_key(self):
        result = subprocess.run(
            [sys.executable, str(PROBE), "--port", "0"],
            env={**os.environ, "RELAY_PROBE_KEY": ""},
            capture_output=True, text=True, timeout=5,
        )
        self.assertEqual(result.returncode, 2)
        self.assertNotIn("Probe listening", result.stdout)
        self.assertIn("Set RELAY_PROBE_KEY", result.stderr)

    def test_rejects_missing_and_wrong_keys_and_browser_origins(self):
        self.assertEqual(self.request("GET")[0], 401)
        self.assertEqual(self.rpc("tools/list", Authorization="Bearer wrong")[0], 401)
        self.assertEqual(self.rpc("tools/list", Origin="https://elsewhere.example")[0], 403)

    def test_other_methods_run_the_gate_and_hide_the_interpreter_version(self):
        key = {"Authorization": f"Bearer {KEY}"}
        for verb in ("PUT", "DELETE", "PATCH", "OPTIONS", "HEAD", "TRACE", "PROPFIND"):
            self.assertEqual(self.request(verb)[0], 401, verb)
            self.assertEqual(self.request(verb, headers=key)[0], 405, verb)
            self.assertEqual(self.request(verb, headers={**key, "Origin": "https://elsewhere.example"})[0],
                             403, verb)
            self.assertEqual(self.request(verb, headers={**key, "Host": "other.example.ts.net"})[0],
                             400, verb)
        for verb in ("GET", "PUT"):
            status, server = self.request_with_headers(verb, headers=key)
            self.assertEqual(status, 405, verb)
            self.assertEqual(server, "relay-funnel-probe", verb)

    def test_initialize_answers_the_revision_relay_uses(self):
        for requested in ("2025-11-25", "2025-03-26"):
            status, body = self.rpc("initialize", {
                "protocolVersion": requested, "capabilities": {},
                "clientInfo": {"name": "probe-test", "version": "1"},
            })
            self.assertEqual(status, 200)
            self.assertEqual(json.loads(body)["result"]["protocolVersion"], "2025-06-18")

    def test_does_not_route_to_owner_or_stream_sse(self):
        headers = {"Authorization": f"Bearer {KEY}"}
        self.assertEqual(self.request("GET", "/board/", headers=headers)[0], 404)
        self.assertEqual(self.request("GET", headers=headers)[0], 405)
        _, body = self.rpc("tools/call", {"name": "delegate"})
        self.assertEqual(json.loads(body)["error"]["code"], -32602)
        _, body = self.rpc("tools/call", {"name": "reachability_probe", "arguments": {"x": 1}})
        self.assertEqual(json.loads(body)["error"]["code"], -32602)

    def test_rejects_oversize_and_unsupported_protocol_header(self):
        headers = {"Authorization": f"Bearer {KEY}", "Content-Type": "application/json"}
        self.assertEqual(self.request("POST", body="x" * 4097, headers=headers)[0], 413)
        self.assertEqual(self.rpc("tools/list", **{"MCP-Protocol-Version": "1900-01-01"})[0], 400)

    def test_slow_drip_cannot_occupy_the_server_for_more_than_exchange_deadline(self):
        with socket.create_connection(("127.0.0.1", self.port), timeout=6) as stalled:
            stalled.sendall(b"POST /mcp HTTP/1.0\r\n")
            try:
                for _ in range(4):
                    time.sleep(0.85)
                    stalled.sendall(b"x")
            except OSError:
                pass
            stalled.settimeout(1.0)
            try:
                self.assertEqual(stalled.recv(1), b"")
            except ConnectionResetError:
                pass
        self.assertEqual(self.rpc("tools/list")[0], 200)

    def test_limits_hosts_to_assigned_funnel_and_loopback_names(self):
        self.assertEqual(self.rpc("ping", Host="mac.example.ts.net")[0], 200)
        self.assertEqual(self.rpc("ping", Host="other.example.ts.net")[0], 400)

    def assert_initialized_notification(self):
        status, body = self.request("POST", body=json.dumps(
            {"jsonrpc": "2.0", "method": "notifications/initialized"}),
            headers={"Authorization": f"Bearer {KEY}", "Content-Type": "application/json"})
        self.assertEqual((status, body), (202, b""))


if __name__ == "__main__":
    unittest.main()
