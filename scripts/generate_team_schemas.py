#!/usr/bin/env python3
"""Generate the native MCP team tool snapshot from the Python definitions."""
import argparse
import copy
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src"))
from mcp_server import TEAM_TOOLS  # noqa: E402

OUTPUT = ROOT / "rust/relay/src/team_schemas.json"
# The native client does not create the Python worker MCP config described here.
NATIVE_OVERRIDES = {
    "dispatch_team_assignment": {
        "description": "Dispatch an assigned team task to its configured worker. Editing work requires an allowed source repository and base commit."
    },
}
# rust/relay/src/team_messages.rs accepts these kinds in addition to Python's MESSAGE_KINDS.
NATIVE_ONLY_MESSAGE_KINDS = ("blocker", "review_request")


def render():
    tools = copy.deepcopy(TEAM_TOOLS)
    by_name = {tool["name"]: tool for tool in tools}
    if len(by_name) != len(tools):
        raise ValueError("Duplicate Python team tool name")
    for name, override in NATIVE_OVERRIDES.items():
        by_name[name].update(override)
    post_kind = by_name["post_team_message"]["inputSchema"]["properties"]["kind"]
    post_kind["enum"] = [*post_kind["enum"], *NATIVE_ONLY_MESSAGE_KINDS]
    return "[\n" + ",\n".join(json.dumps(tool, separators=(",", ":")) for tool in tools) + "\n]\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail if the snapshot needs regeneration")
    args = parser.parse_args()
    generated = render()
    if args.check:
        if not OUTPUT.exists() or OUTPUT.read_text(encoding="utf-8") != generated:
            parser.exit(1, "Native team schemas are stale; run python3 scripts/generate_team_schemas.py\n")
    else:
        OUTPUT.write_text(generated, encoding="utf-8")


if __name__ == "__main__":
    main()
