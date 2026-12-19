#!/usr/bin/env python3
"""Temporary, standalone MCP connectivity probe. Never starts or imports Relay."""
import argparse
import hashlib
import hmac
import json
import os
import re
import socket
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

VERSIONS = ("2025-06-18",)
MAX_BODY = 4096
TOOL = {
    "name": "reachability_probe",
    "description": "Returns a fixed response. Does not contact Agent Relay.",
    "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
}


class ProbeServer(HTTPServer):
    def handle_error(self, *_):
        print("Probe could not complete a request.", file=sys.stderr)


class ProbeHandler(BaseHTTPRequestHandler):
    def setup(self):
        super().setup()
        # Bound the whole HTTP exchange, not just the time between bytes.
        self.connection.settimeout(3)
        self.deadline = threading.Timer(3, self._end_connection)
        self.deadline.daemon = True
        self.deadline.start()

    def _end_connection(self):
        try:
            self.connection.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass  # The request may have already closed the socket.

    def finish(self):
        self.deadline.cancel()
        super().finish()

    def log_message(self, *_):
        # Do not log connector addresses, request fields, URLs or credentials.
        pass

    def reply(self, status, body=None, headers=()):
        payload = b"" if body is None else json.dumps(body).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Connection", "close")
        self.send_header("Cache-Control", "no-store")
        if body is not None:
            self.send_header("Content-Type", "application/json")
        for name, value in headers:
            self.send_header(name, value)
        self.end_headers()
        if payload:
            self.wfile.write(payload)

    def allowed(self):
        hosts = self.headers.get_all("Host", [])
        if len(hosts) != 1 or hosts[0].lower() not in self.server.hosts:
            self.reply(400)
        elif self.path != "/mcp":
            self.reply(404)
        elif self.headers.get("Origin") is not None:
            self.reply(403)
        else:
            auth = self.headers.get_all("Authorization", [])
            if len(auth) == 1:
                scheme, _, presented = auth[0].partition(" ")
                digest = hashlib.sha256(presented.encode("latin-1")).digest()
                if scheme.lower() == "bearer" and hmac.compare_digest(digest, self.server.auth_digest):
                    return True
            self.reply(401, headers=(("WWW-Authenticate", "Bearer"),))
        return False

    def version_string(self):
        return "relay-funnel-probe"

    def __getattr__(self, name):
        # BaseHTTPRequestHandler answers 501 for a verb with no do_ method,
        # before Host, Origin and key checks run. Gate every verb instead.
        if name.startswith("do_"):
            return self._method_not_allowed
        raise AttributeError(name)

    def _method_not_allowed(self):
        if self.allowed():
            self.reply(405, headers=(("Allow", "GET, POST"),))

    def do_GET(self):
        if self.allowed():
            self.reply(405, headers=(("Allow", "POST"),))

    do_PUT = do_DELETE = do_PATCH = do_OPTIONS = do_TRACE = _method_not_allowed

    def do_HEAD(self):
        if self.allowed():
            self.reply(405, body=None, headers=(("Allow", "GET, POST"),))

    def do_POST(self):
        if not self.allowed():
            return
        if self.headers.get("Transfer-Encoding") is not None:
            self.reply(400)
            return
        lengths = self.headers.get_all("Content-Length", [])
        if len(lengths) != 1 or re.fullmatch(r"[0-9]{1,10}", lengths[0]) is None:
            self.reply(400)
            return
        length = int(lengths[0])
        if length > MAX_BODY:
            self.reply(413)
            return
        if self.headers.get_content_type() != "application/json":
            self.reply(415)
            return
        versions = self.headers.get_all("MCP-Protocol-Version", [])
        if len(versions) > 1 or (versions and versions[0] not in VERSIONS):
            self.reply(400)
            return
        try:
            data = self.rfile.read(length)
            message = json.loads(data.decode("utf-8")) if len(data) == length else None
        except (ValueError, RecursionError):
            message = None
        if (not isinstance(message, dict) or message.get("jsonrpc") != "2.0"
                or not isinstance(message.get("method"), str)):
            self.reply(400)
            return
        if "id" not in message:
            self.reply(202)
            return
        ident = message["id"]
        if type(ident) not in (int, str):
            self.reply(400)
            return
        result = {"jsonrpc": "2.0", "id": ident}
        method, params = message["method"], message.get("params", {})
        if not isinstance(params, dict):
            result["error"] = {"code": -32602, "message": "Invalid params"}
        elif method == "initialize" and isinstance(params.get("protocolVersion"), str):
            requested = params["protocolVersion"]
            result["result"] = {
                "protocolVersion": requested if requested in VERSIONS else VERSIONS[0],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "relay-funnel-probe", "version": "1"},
            }
        elif method == "initialize":
            result["error"] = {"code": -32602, "message": "Invalid params"}
        elif method == "ping":
            result["result"] = {}
        elif method == "tools/list":
            result["result"] = {"tools": [TOOL]}
        elif method == "tools/call":
            if params.get("name") == TOOL["name"] and params.get("arguments", {}) == {}:
                result["result"] = {"content": [{"type": "text", "text": "relay-funnel-probe: ok"}]}
            else:
                result["error"] = {"code": -32602, "message": "Unknown tool or arguments"}
        else:
            result["error"] = {"code": -32601, "message": "Method not found"}
        self.reply(200, result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8765)
    parser.add_argument("--public-host", help="Exact public Funnel hostname, without scheme or path")
    args = parser.parse_args()
    if args.public_host and re.fullmatch(
        r"(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.){2}ts\.net", args.public_host
    ) is None:
        parser.error("--public-host must be a machine hostname under a .ts.net tailnet")
    if not 0 <= args.port <= 65535:
        parser.error("--port must be between 0 and 65535")
    key = os.environ.pop("RELAY_PROBE_KEY", "")
    if re.fullmatch(r"[A-Za-z0-9_-]{24,128}", key) is None:
        parser.error("Set RELAY_PROBE_KEY to a new random URL-safe key (24–128 characters)")
    try:
        with ProbeServer(("127.0.0.1", args.port), ProbeHandler) as server:
            server.hosts = {f"127.0.0.1:{server.server_port}"}
            if args.public_host:
                server.hosts.update((args.public_host, f"{args.public_host}:443"))
            server.auth_digest = hashlib.sha256(key.encode("ascii")).digest()
            del key
            print(f"Probe listening on http://127.0.0.1:{server.server_port}/mcp", flush=True)
            server.serve_forever()
    except KeyboardInterrupt:
        return
    except OSError as exc:
        parser.exit(1, f"Could not serve the probe: {exc.strerror}\n")


if __name__ == "__main__":
    main()
