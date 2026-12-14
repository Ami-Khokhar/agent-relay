"""Owner-facing history and usage commands."""
import argparse
import json
import os
import unicodedata
from urllib.parse import urlencode

import mcp_server


def _display(value):
    return "".join(c if not unicodedata.category(c).startswith("C") else "\\u%04x" % ord(c) for c in str(value))


def _usage_line(label, row):
    return (f"{_display(label)}: {row.get('taskCount', 0)} tasks, "
            f"{row.get('runtimeMs', 0)} ms, "
            f"tokens in {row.get('inputTokens', 0)} (missing {row.get('inputTokensMissing', 0)}), "
            f"out {row.get('outputTokens', 0)} (missing {row.get('outputTokensMissing', 0)})")


def main(command, argv, base_url):
    parser = argparse.ArgumentParser(prog="agent-relay " + command)
    if command == "history":
        parser.add_argument("kind", choices=("tasks", "conversations"))
    # Parse the kind first so help and validation show only applicable filters.
    kind = argv[0] if command == "history" and argv and argv[0] in ("tasks", "conversations") else None
    keys = (mcp_server.HISTORY_CONVERSATION_FILTERS if kind == "conversations"
            else mcp_server.HISTORY_TASK_FILTERS)
    for key in keys:
        flag = "--" + "".join("-" + c.lower() if c.isupper() else c for c in key)
        if key == "unreadOnly":
            parser.add_argument(flag, action="store_true", default=None, dest=key)
        else:
            parser.add_argument(flag, dest=key)
    if command == "history":
        parser.add_argument("--limit", type=int)
        parser.add_argument("--cursor")
    parser.add_argument("--json", action="store_true")
    args = vars(parser.parse_args(argv))
    if mcp_server._worker_context() or "AGENT_RELAY_TEAM_TOKEN" in os.environ:
        raise ValueError("history is available only to the relay owner")
    as_json = args.pop("json")
    endpoint = args.pop("kind", "usage")
    if args.get("limit") is not None and args["limit"] <= 0:
        raise ValueError("limit must be a positive integer")
    query = {key: str(value).lower() if isinstance(value, bool) else value
             for key, value in args.items() if value is not None}
    path = "/v1/history/" + endpoint
    if query:
        path += "?" + urlencode(query)
    value = mcp_server._relay_request(base_url, path)
    if as_json:
        print(json.dumps(value))
    elif endpoint == "usage":
        print(_usage_line("Total", value.get("totals", {})))
        for group, field in (("byAgent", "agentId"), ("byWorkflow", "workflowId"), ("byTeam", "teamId")):
            for row in value.get(group, []):
                print(_usage_line(group + " " + str(row.get(field, "")), row))
    else:
        rows = value.get("tasks" if endpoint == "tasks" else "messages", [])
        if not rows:
            print("No " + endpoint + " found.")
        for row in rows:
            fields = ("id", "agentId", "status") if endpoint == "tasks" else ("id", "surface", "author", "body")
            print(" | ".join(_display(row[key]) for key in fields if row.get(key) is not None))
        if value.get("nextCursor"):
            print("Next cursor: " + _display(value["nextCursor"]))
    return 0
