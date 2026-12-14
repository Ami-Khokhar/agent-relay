"""Shared helpers for the agent-relay test suite."""
from __future__ import annotations

import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib import error as urlerror
from urllib import request as urlrequest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PYTHON = sys.executable
SERVER = os.path.join(ROOT, "src", "server.py")

# What a calm host reports, so no test reads the developer's real machine. The pressure stubs are
# used on every relay this helper starts: the submission preflight reads the host whether or not
# the guard thread runs, so a critical real machine would fail every workflow test.
PROBE_STUBS = {
    "sysctl": """#!/bin/sh
case "$2" in
  vm.memory_pressure) echo 0 ;;
  kern.memorystatus_level) echo 60 ;;
  vm.swapusage) echo "total = 2048.00M  used = 100.00M  free = 1948.00M  (encrypted)" ;;
  *) exit 1 ;;
esac
""",
    "pmset": """#!/bin/sh
echo "Note: No thermal warning level has been recorded"
""",
}
MCP_SERVER = os.path.join(ROOT, "src", "mcp_server.py")
FAKE_ADAPTER = os.path.join(ROOT, "test", "fixtures", "fake_stdio_adapter.py")
TOKEN = "relay-test-token"
# A fake command agent that prints the arguments it was started with (everything after the script).
PRINT_ARGV = ["-c", "import json, sys; print(json.dumps(sys.argv[1:]))"]
# A fake stdio adapter that returns its own arguments as the task output.
STDIO_ARGV = (
    "import json, sys\n"
    "sys.stdin.read()\n"
    "print(json.dumps({'protocolVersion': 'relay.adapter/v1', 'status': 'completed',\n"
    "                  'output': json.dumps(sys.argv[1:])}))\n"
)


def newer_version(installed):
    return "%d.0.0" % (int(installed.split(".")[0]) + 1)


def free_port():
    # The OS can reissue a port after we close the socket but before the
    # subprocess binds. Reserve each candidate once across this CI run.
    ports = os.environ.get("RELAY_TEST_PORTS")
    for _ in range(100):
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
            if ports:
                try:
                    os.mkdir(os.path.join(ports, str(port)))
                except FileExistsError:
                    continue
            return port
    raise RuntimeError("could not reserve a unique loopback test port")


class Relay:
    """Spawns the given server.py (default src/server.py) with an agent registry and talks over HTTP."""

    def __init__(self, agent, env=None, server=SERVER, files=None):
        self.dir = tempfile.mkdtemp(prefix="a2a-relay-")
        self.config = os.path.join(self.dir, "agents.json")
        # A role's promptFile resolves against the registry's directory, so write it here first.
        for name, text in (files or {}).items():
            path = os.path.join(self.dir, name)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)
        self.write_registry(agent)
        self.port = free_port()
        # No test reads the developer's real host. The guard thread is off, and the probes answer
        # from stubs, because the submission preflight reads pressure whether or not the guard
        # runs: a critical real machine would otherwise fail every workflow test.
        probes = {}
        for name, body in PROBE_STUBS.items():
            path = os.path.join(self.dir, name)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(body)
            os.chmod(path, 0o755)
            probes["AGENT_RELAY_" + name.upper()] = path
        child_env = {**os.environ, "A2A_RELAY_PORT": str(self.port), "A2A_AGENTS_FILE": self.config,
                     "AGENT_RELAY_TOKEN": TOKEN, "AGENT_RELAY_PRESSURE_GUARD": "0", **probes}
        # Each relay gets its own preference store so tests cannot read or mutate the
        # developer's preferences. A per-relay env override below still takes precedence.
        child_env["AGENT_RELAY_PREFERENCES_FILE"] = os.path.join(self.dir, "preferences.json")
        # Keep each child relay's durable stores private unless the test explicitly
        # supplies a path. The legacy state alias must be isolated too: older
        # relay code may consult it when the canonical variable is absent.
        overrides = env or {}
        state_dir = os.path.join(self.dir, "state")
        # An explicit legacy override is meaningful when no canonical override
        # is supplied. Ignore both inherited developer values in all cases.
        if "AGENT_RELAY_STATE_DIR" in overrides:
            state_dir = overrides["AGENT_RELAY_STATE_DIR"]
        elif "A2A_RELAY_STATE_DIR" in overrides:
            state_dir = overrides["A2A_RELAY_STATE_DIR"]
        child_env["AGENT_RELAY_STATE_DIR"] = state_dir
        child_env["A2A_RELAY_STATE_DIR"] = state_dir
        child_env["AGENT_ARTIFACTS_DIR"] = os.path.join(self.dir, "artifacts")
        # A caller must opt into a test reader; never run the developer's configured probe.
        child_env.pop("AGENT_RELAY_TEMP_READER", None)
        child_env.pop("AGENT_RELAY_TEMP_WARN_C", None)
        for name, value in overrides.items():
            # A None value means unset, so a test can prove what the relay does without it.
            if value is None:
                child_env.pop(name, None)
            else:
                child_env[name] = value
        self.proc = subprocess.Popen(
            [PYTHON, server], cwd=ROOT, env=child_env,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        self.base = f"http://127.0.0.1:{self.port}"
        try:
            self._wait_ready()
        except BaseException:
            self.close()  # a relay that never became ready must not outlive the failed start
            raise

    def write_registry(self, config):
        """Write the registry. A dict with an ``agents`` key is used as it is, so a test can declare
        top-level keys such as ``roles``; otherwise it is one agent or a list of them."""
        if isinstance(config, dict) and "agents" in config:
            document = config
        else:
            document = {"agents": config if isinstance(config, list) else [config]}
        with open(self.config, "w", encoding="utf-8") as handle:
            json.dump(document, handle)

    def reload(self):
        """Reload the registry, as POST /v1/admin/reload does, and return the response."""
        return self.request("POST", "/v1/admin/reload")

    def _wait_ready(self):
        # Generous: the suite also runs on a loaded CI runner, where the interpreter alone can take
        # a second or two to import the server.
        deadline = time.time() + 15
        while time.time() < deadline:
            if self.proc.poll() is not None:
                _, stderr = self.proc.communicate()
                raise RuntimeError(f"relay exited {self.proc.returncode}: "
                                   f"{stderr.decode('utf-8', 'replace')}")
            try:
                with urlrequest.urlopen(self.base + "/healthz", timeout=0.5) as response:
                    if response.status == 200 and os.path.realpath(json.load(response)["registry"]) == os.path.realpath(self.config):
                        return
            except Exception:  # noqa: BLE001 - retry until the listener is up
                time.sleep(0.02)
        raise RuntimeError("relay did not start")

    def request(self, method, path, body=None, headers=None, token=TOKEN):
        if isinstance(body, str):
            data = body.encode("utf-8")  # raw body, sent as-is
        else:
            data = json.dumps(body).encode("utf-8") if body is not None else None
        base_headers = {"content-type": "application/json"} if data else {}
        if token:
            base_headers["authorization"] = f"Bearer {token}"
        headers = {**base_headers, **(headers or {})}
        request = urlrequest.Request(self.base + path, data=data, method=method, headers=headers)
        try:
            with urlrequest.urlopen(request, timeout=10) as response:
                return response.status, json.loads(response.read().decode("utf-8") or "null")
        except urlerror.HTTPError as exc:
            return exc.code, json.loads(exc.read().decode("utf-8") or "null")

    def submit(self, **body):
        return self.request("POST", "/v1/tasks", body)

    def wait_task(self, task_id, timeout=10):
        deadline = time.time() + timeout
        while time.time() < deadline:
            _, task = self.request("GET", f"/v1/tasks/{task_id}")
            if task.get("status") not in ("queued", "running"):
                return task
            time.sleep(0.02)
        raise RuntimeError("task did not finish")

    def run_task(self, **body):
        _, submitted = self.submit(**body)
        return self.wait_task(submitted["id"])

    def close(self):
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        for stream in (self.proc.stdout, self.proc.stderr):
            if stream is not None:
                stream.close()
        shutil.rmtree(self.dir, ignore_errors=True)


def start_http_server(handler):
    """handler(request) -> None; returns (server, port)."""

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *args):
            pass

        def do_POST(self):
            handler(self)

        def do_GET(self):
            handler(self)

        def do_DELETE(self):
            handler(self)

        def do_PUT(self):
            handler(self)

        def do_PATCH(self):
            handler(self)

        def do_CONNECT(self):
            handler(self)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    port = server.server_address[1]
    threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True).start()
    return server, port


def stop_http_server(server):
    server.shutdown()
    server.server_close()


def send_json(handler_request, status, value):
    body = json.dumps(value).encode("utf-8")
    handler_request.send_response(status)
    handler_request.send_header("content-type", "application/json")
    handler_request.send_header("content-length", str(len(body)))
    handler_request.end_headers()
    handler_request.wfile.write(body)


class McpClient:
    """Spawns src/mcp_server.py and speaks JSON-RPC 2.0 over its stdio.

    Unless the caller supplies XDG_CACHE_HOME, the client gets a private temporary
    cache so initialize never reads or rewrites the developer's real notice cache;
    close() removes only that temporary cache, never a caller-supplied one."""

    def __init__(self, relay_url, env=None, server=MCP_SERVER):
        env = dict(env or {})
        self.cache_home = None
        if not env.get("XDG_CACHE_HOME"):
            self.cache_home = tempfile.TemporaryDirectory(prefix="agent-relay-mcp-cache-")
            env["XDG_CACHE_HOME"] = self.cache_home.name
        # The canonical URL takes precedence over the legacy alias in mcp_server.
        env.setdefault("AGENT_RELAY_URL", env.get("A2A_RELAY_URL", relay_url))
        env = {**os.environ, "A2A_RELAY_URL": relay_url, "AGENT_RELAY_TOKEN": TOKEN, **env}
        self.proc = subprocess.Popen(
            [PYTHON, server], cwd=ROOT, env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        self.lock = threading.Lock()
        self.pending = {}
        self.next_id = 1
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        for line in self.proc.stdout:
            line = line.strip()
            if not line:
                continue
            try:
                message = json.loads(line)
            except ValueError:
                continue
            with self.lock:
                callback = self.pending.pop(message.get("id"), None)
            if callback is not None:
                callback(message)

    def call(self, method, params=None, timeout=15):
        with self.lock:
            request_id = self.next_id
            self.next_id += 1
            event = threading.Event()
            box = {}
            self.pending[request_id] = lambda message: (box.__setitem__("message", message), event.set())
        payload = {"jsonrpc": "2.0", "id": request_id, "method": method}
        if params is not None:
            payload["params"] = params
        self.proc.stdin.write((json.dumps(payload) + "\n").encode("utf-8"))
        self.proc.stdin.flush()
        if not event.wait(timeout):
            raise TimeoutError(method)
        return box["message"]

    def call_tool(self, name, arguments, timeout=15):
        message = self.call("tools/call", {"name": name, "arguments": arguments}, timeout=timeout)
        if "error" in message:
            raise RuntimeError(message["error"]["message"])
        return message["result"]

    def close(self):
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        for stream in (self.proc.stdout, self.proc.stderr):
            if stream is not None:
                stream.close()
        if self.cache_home is not None:
            self.cache_home.cleanup()
            self.cache_home = None
