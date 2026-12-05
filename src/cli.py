#!/usr/bin/env python3
"""agent-relay command-line entry point.

Installed on PATH by scripts/install-service.sh (the wrapper execs this file
with the checkout's python). Each subcommand answers a question a person asks
after installing the relay; the HTTP API itself stays in src/server.py.
"""
import json
import sys
from pathlib import Path
from urllib import error as urlerror
from urllib import request as urlrequest

sys.path.insert(0, str(Path(__file__).resolve().parent))

import release_discovery  # noqa: E402
import server  # noqa: E402

CHECKOUT = Path(__file__).resolve().parent.parent


def _relay_url():
    # The installer's wrapper sets AGENT_RELAY_PORT, so this names the port the
    # service was installed with; an explicit relay URL still wins.
    explicit = server._env("AGENT_RELAY_URL", "A2A_RELAY_URL")
    if explicit:
        return explicit.rstrip("/")
    host = server.HOST if server.HOST != "0.0.0.0" else "127.0.0.1"
    return f"http://{host}:{server.PORT}"


def _info(argv):
    if argv:
        print("usage: agent-relay info", file=sys.stderr)
        return 2
    print(f"relay: {_relay_url()}")
    print(f"artifact: {release_discovery.RELEASES_PAGE_URL}")
    print(f"token: {server.token_path()}")
    print(f"checkout: {CHECKOUT}")
    return 0


def _decide(task_id, decision, reason=None):
    """Ask the relay to answer one pending submission. Owner token, loopback only."""
    body = {"taskId": task_id, "decision": decision}
    if reason:
        body["reason"] = reason
    token = server.load_token()
    request = urlrequest.Request(
        _relay_url() + "/v1/admin/approvals", data=json.dumps(body).encode("utf-8"),
        method="POST", headers={"content-type": "application/json",
                                "authorization": f"Bearer {token}"})
    try:
        with urlrequest.urlopen(request, timeout=15) as response:
            task = json.loads(response.read().decode("utf-8"))
    except urlerror.HTTPError as exc:
        payload = exc.read().decode("utf-8")
        try:
            message = json.loads(payload).get("message") or json.loads(payload).get("error")
        except ValueError:
            message = payload
        print(f"error: {message}", file=sys.stderr)
        return 1
    print(f"{task['id']} {task['status']} {task.get('agentId')}")
    return 0


def _approve(argv):
    if len(argv) != 1:
        print("usage: agent-relay approve <taskId>", file=sys.stderr)
        return 2
    return _decide(argv[0], "approve")


def _deny(argv):
    if not argv:
        print("usage: agent-relay deny <taskId> [reason]", file=sys.stderr)
        return 2
    return _decide(argv[0], "deny", " ".join(argv[1:]) or None)


def main(argv):
    commands = {"info": _info, "approve": _approve, "deny": _deny}
    if not argv or argv[0] in ("-h", "--help", "help"):
        print(__doc__.strip().splitlines()[0])
        print("usage: agent-relay <command>\ncommands: " + ", ".join(sorted(commands)))
        return 0
    command = commands.get(argv[0])
    if command is None:
        print(f"error: unknown command: {argv[0]}\n"
              f"commands: {', '.join(sorted(commands))}", file=sys.stderr)
        return 2
    return command(argv[1:]) or 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
