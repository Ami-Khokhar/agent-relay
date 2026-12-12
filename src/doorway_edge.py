"""Separate unprivileged Funnel ingress and owner-side scoped Unix broker."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import socket
import socketserver
import sqlite3
import stat
import threading
import time

from . import funnel_doorway as d


class Bounded(socketserver.ThreadingMixIn):
    daemon_threads = True
    request_queue_size = 8

    def __init__(self, *args):
        self.slots = threading.BoundedSemaphore(8)
        self.guard = threading.Lock()
        super().__init__(*args)

    def process_request(self, request, address):
        if not self.slots.acquire(False):
            self.shutdown_request(request)
            return
        try:
            super().process_request(request, address)
        except BaseException:
            self.slots.release()
            raise

    def process_request_thread(self, request, address):
        try:
            super().process_request_thread(request, address)
        finally:
            self.slots.release()

    def handle_error(self, request, address):
        # Do not send request data or credentials to stderr.
        print("Doorway exchange failed", flush=True)


class PublicServer(Bounded, d.DoorwayServer):
    def admit(self, now):
        with self.guard:
            return super().admit(now)


class Broker(Bounded, socketserver.UnixStreamServer):
    pass


def receive(stream):
    line = stream.readline(65537)
    if not line.endswith(b"\n") or len(line) > 65536:
        raise OSError("invalid broker frame")
    try:
        return json.loads(line, object_pairs_hook=d.only_items, parse_constant=d.reject_constant)
    except (ValueError, RecursionError) as exc:
        raise OSError("invalid broker message") from exc


class Session(socketserver.StreamRequestHandler):
    """One authenticated connection permits at most one scoped tool call."""
    timeout = 3

    def handle(self):
        timer = threading.Timer(4, self.expire)
        timer.daemon = True
        timer.start()
        try:
            header = receive(self.rfile)
            if not isinstance(header, str):
                return
            root = self.server.root
            d.private_state(root)
            with contextlib.closing(d.connect(root / "doorway.sqlite3")) as db:
                principal = d.authenticate(db, header, int(time.time()))
                self.wfile.write(b'{"ok":true}\n')
                call = receive(self.rfile)
                if call is None:
                    return
                if not isinstance(call, list) or len(call) != 2 or not isinstance(call[0], str):
                    return
                result = d.dispatch_tool(db, principal, d.profiles_at(root, isolated=True), *call)
                self.wfile.write(d.encode({"ok": result}) + b"\n")
        except d.Refusal as exc:
            self.wfile.write(d.encode({"error": str(exc)}) + b"\n")
        except (sqlite3.Error, OSError):
            # Closing the socket fails the HTTP request without redispatch.
            return
        finally:
            timer.cancel()

    def expire(self):
        with contextlib.suppress(OSError):
            self.request.shutdown(socket.SHUT_RDWR)


class Public(d.Doorway):
    def exchange(self, message):
        self.channel.sendall(d.encode(message) + b"\n")
        reply = receive(self.stream)
        if "error" in reply:
            raise d.Refusal(reply["error"])
        return reply["ok"]

    def authorize(self, header):
        self.channel = socket.socket(socket.AF_UNIX)
        self.channel.settimeout(2)
        self.channel.connect(str(self.server.path))
        self.stream = self.channel.makefile("rb")
        self.exchange(header)

    def invoke(self, name, args):
        self.called = True
        return self.exchange([name, args])

    def finish(self):
        if hasattr(self, "stream"):
            if not getattr(self, "called", False):
                with contextlib.suppress(OSError):
                    self.channel.sendall(b"null\n")
            self.stream.close()
        if hasattr(self, "channel"):
            self.channel.close()
        super().finish()


def validate_socket(path):
    info = path.lstat()
    parent = path.parent.lstat()
    if (os.getuid() in (0, info.st_uid) or not stat.S_ISSOCK(info.st_mode)
            or not stat.S_ISDIR(parent.st_mode) or parent.st_uid != info.st_uid
            or parent.st_mode & 0o027 or info.st_mode & 0o007):
        raise d.Refusal("use a separate unprivileged account and a protected broker socket")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--socket", type=Path, required=True)
    sub = parser.add_subparsers(dest="command", required=True)
    broker = sub.add_parser("broker")
    broker.add_argument("--state", type=Path, default=Path.home() / ".agent-relay/funnel-doorway")
    serve = sub.add_parser("serve")
    serve.add_argument("--public-host", required=True)
    serve.add_argument("--port", type=int, default=43125)
    args = parser.parse_args()
    path = args.socket
    for name in ("AGENT_RELAY_TOKEN", "A2A_RELAY_TOKEN"):
        os.environ.pop(name, None)
    try:
        if args.command == "broker":
            parent = path.parent.lstat()
            if not stat.S_ISDIR(parent.st_mode) or parent.st_uid != os.getuid() or parent.st_mode & 0o027:
                raise d.Refusal("broker directory must be owner-controlled with mode 0750")
            os.umask(0o077)
            d.private_state(args.state)
            with Broker(str(path), Session) as server:
                try:
                    server.root = args.state
                    path.chmod(0o660)
                    server.serve_forever()
                finally:
                    path.unlink()
        else:
            if not d.FUNNEL_HOST.fullmatch(args.public_host) or not 0 < args.port <= 65535:
                parser.error("supply the assigned Funnel host and valid port")
            validate_socket(path)
            with PublicServer(("127.0.0.1", args.port), Public) as server:
                server.hosts = {args.public_host, args.public_host + ":443"}
                server.path = path
                server.serve_forever()
    except (d.Refusal, OSError) as exc:
        parser.exit(1, f"Doorway: {exc}\n")
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
