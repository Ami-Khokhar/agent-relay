import contextlib
import json
from pathlib import Path
import socket
import tempfile
import threading
import unittest
from http.client import HTTPConnection

from src import funnel_doorway as d
from src import doorway_edge as edge


@contextlib.contextmanager
def running(server):
    with server:
        thread = threading.Thread(target=server.serve_forever, args=(.02,))
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


class EdgeTests(unittest.TestCase):
    def test_same_account_cannot_start_public_ingress(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "broker"
            with socket.socket(socket.AF_UNIX) as sock:
                sock.bind(str(path))
                with self.assertRaises(d.Refusal):
                    edge.validate_socket(path)

    def test_broker_authenticates_and_limits_public_profiles(self):
        with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
            root = Path(tmp)
            path = root / "broker"
            toy = {"agentId": "local", "cwd": tmp, "input": "private"}
            (root / "profiles.json").write_text(json.dumps({
                "toy": toy, "safe": dict(toy, doorwayPin="a"*64),
                "private": dict(toy, doorwayPin="c"*64)}))
            (root / "profiles.json").chmod(0o600)
            db = stack.enter_context(contextlib.closing(d.connect(root / "doorway.sqlite3")))
            (root / "doorway.sqlite3").chmod(0o600)
            key = d.issue(db, "client", ["safe", "toy"], d.profiles_at(root))
            broker = stack.enter_context(running(edge.Broker(str(path), edge.Session)))
            broker.root = root
            server = stack.enter_context(running(edge.PublicServer(("127.0.0.1", 0), edge.Public)))
            server.hosts = {"relay.example.ts.net"}
            server.path = path
            slow = stack.enter_context(socket.create_connection(server.server_address))
            slow.sendall(b"POST ")
            def call(name, bearer=key, host="relay.example.ts.net", args=None, path="/mcp"):
                with contextlib.closing(HTTPConnection(*server.server_address, timeout=2)) as client:
                    headers = {"Host": host, "Content-Type": "application/json"}
                    if bearer is not None:
                        headers["Authorization"] = "Bearer " + bearer
                    client.request("POST", path, json.dumps({
                        "jsonrpc": "2.0", "method": "tools/call", "id": 1, "params": {"name": name, "arguments": args or {}}
                    }), headers)
                    response = client.getresponse()
                    return response.status, response.read()
            self.assertEqual(call("list_profiles", host="localhost")[0], 403)
            self.assertEqual(call("list_profiles", "invalid")[0], 401)
            status, body = call("list_profiles")
            self.assertEqual(status, 200)
            self.assertEqual(json.loads(json.loads(body)["result"]["content"][0]["text"]),
                             {"profiles": ["safe"]})
            self.assertIn(b"tool_not_allowed", call("approve")[1])
            # An expired credential and a missing credential cannot reach the broker.
            expired = d.issue(db, "expired", ["safe"], d.profiles_at(root), now=1, ttl=60)
            self.assertEqual(call("list_profiles", expired)[0], 401)
            self.assertEqual(call("list_profiles", None)[0], 401)
            # A valid scoped key cannot submit an unscoped profile.
            scoped = d.issue(db, "scoped", ["safe"], d.profiles_at(root))
            self.assertIn(b"profile_not_allowed", call("submit_job", scoped,
                          args={"profile": "private", "requestId": "r1"})[1])
            for path in ("/v1/tasks", "/board", "/artifacts"):
                self.assertEqual(call("list_profiles", path=path)[0], 404)
            self.assertEqual(db.execute("SELECT count(*) FROM jobs").fetchone()[0], 0)
            d.revoke(db, "client")
            self.assertEqual(call("list_profiles")[0], 401)

    def test_saturated_ingress_drops_excess_connection_and_recovers(self):
        with running(edge.PublicServer(("127.0.0.1", 0), edge.Public)) as server:
            for _ in range(8):
                self.assertTrue(server.slots.acquire(False))
            with socket.create_connection(server.server_address, timeout=1) as sock:
                self.assertEqual(sock.recv(1), b"")
            server.slots.release()
            with contextlib.closing(HTTPConnection(*server.server_address, timeout=1)) as client:
                server.hosts = {"relay.example.ts.net"}
                client.request("POST", "/mcp", headers={"Host": "relay.example.ts.net"})
                self.assertEqual(client.getresponse().status, 401)
