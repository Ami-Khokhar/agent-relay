#!/usr/bin/env python3
"""agent-relay command-line entry point.

Installed into ~/.local/bin by scripts/install-service.sh (add that directory
to PATH to run it by name); the wrapper execs this file with the checkout's
python. Each subcommand answers a question a person asks after installing the
relay; the HTTP API itself stays in src/server.py.
"""
import sys
import json
from urllib.parse import quote, urlencode
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import release_discovery  # noqa: E402
import native_worker  # noqa: E402
import mcp_server  # noqa: E402
import server  # noqa: E402

CHECKOUT = Path(__file__).resolve().parent.parent


def _relay_url():
    # The installer's wrapper sets AGENT_RELAY_PORT, so this names the port the
    # service was installed with; an explicit relay URL still wins.
    explicit = server._env("AGENT_RELAY_URL", "A2A_RELAY_URL")
    if explicit:
        return explicit.rstrip("/")
    return server._relay_url()


def _print_info():
    print(f"relay: {_relay_url()}")
    print(f"artifact: {release_discovery.RELEASES_PAGE_URL}")
    print(f"token: {server.token_path()}")
    print(f"checkout: {CHECKOUT}")


def _doorway_pin(argv):
    if len(argv) != 2:
        raise ValueError("usage: agent-relay doorway-pin <agent-id> <absolute-cwd>")
    agents = server.load_registry(str(server.config_path()))
    agent = agents.get(argv[0])
    if agent is None:
        raise ValueError(f"unknown agent: {argv[0]}")
    print(native_worker.registry_pin(agent, argv[1]))


def _sessions(argv):
    usage = "usage: agent-relay sessions create NAME | list [NAME] | rename ID NAME"
    if len(argv) == 2 and argv[0] == "create":
        value = mcp_server._relay_request(_relay_url(), "/v1/sessions", method="POST", body={"name": argv[1]})
    elif argv and argv[0] == "list" and len(argv) <= 2:
        path = "/v1/sessions" + ("?" + urlencode({"name": argv[1]}) if len(argv) == 2 else "")
        value = mcp_server._relay_request(_relay_url(), path)
    elif len(argv) == 3 and argv[0] == "rename":
        path = "/v1/sessions/" + quote(argv[1], safe="") + "/rename"
        value = mcp_server._relay_request(_relay_url(), path, method="POST", body={"name": argv[2]})
    else:
        raise ValueError(usage)
    print(json.dumps(value))


def main(argv):
    commands = {"info": _print_info}
    if not argv or argv[0] in ("-h", "--help", "help"):
        print(__doc__.strip().splitlines()[0])
        print("usage: agent-relay <command>\ncommands: " +
              ", ".join(sorted((*commands, "doorway-pin <agent-id> <absolute-cwd>", "sessions", "preferences", "status", "history", "usage", "inbox", "tasks"))))
        return 0
    if argv[0] == "tasks":
        import task_cli
        try:
            return task_cli.main(argv[1:], _relay_url())
        except (OSError, ValueError, mcp_server.RelayError) as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 2
    if argv[0] == "inbox":
        import inbox_cli
        try:
            return inbox_cli.main(argv[1:], _relay_url())
        except (ValueError, mcp_server.RelayError) as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 2
    if argv[0] in ("history", "usage"):
        import history_cli
        try:
            return history_cli.main(argv[0], argv[1:], _relay_url())
        except (ValueError, mcp_server.RelayError) as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 2
    if argv[0] == "status":
        import relay_status
        return relay_status.main(argv[1:], _relay_url())
    if argv[0] == "preferences":
        import preferences_cli
        return preferences_cli.main(argv[1:])
    if argv[0] == "sessions":
        try:
            _sessions(argv[1:])
        except (ValueError, mcp_server.RelayError) as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 2
        return 0
    if argv[0] == "doorway-pin":
        try:
            _doorway_pin(argv[1:])
        except (OSError, ValueError) as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 2
        return 0
    command = commands.get(argv[0])
    if command is None:
        print(f"error: unknown command: {argv[0]}\n"
              f"commands: {', '.join(sorted(commands))}", file=sys.stderr)
        return 2
    command()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
