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


NATIVE_TOOLS = [{'name': 'list_team_checkpoints',
  'description': 'List saved checkpoints for a team assignment; only the owner or lead can read '
                 'them.',
  'inputSchema': {'type': 'object',
                  'required': ['teamId', 'assignmentId'],
                  'additionalProperties': False,
                  'properties': {'teamId': {'type': 'string', 'minLength': 1},
                                 'assignmentId': {'type': 'string', 'minLength': 1}}},
  'annotations': {'readOnlyHint': True, 'openWorldHint': False}},
 {'name': 'request_task_handoff',
  'description': 'Request continuation of an assignment from a saved checkpoint. The owner or lead '
                 'may request; owner consent is required.',
  'inputSchema': {'type': 'object',
                  'required': ['teamId', 'assignmentId', 'agentId'],
                  'additionalProperties': False,
                  'properties': {'teamId': {'type': 'string', 'minLength': 1},
                                 'assignmentId': {'type': 'string', 'minLength': 1},
                                 'agentId': {'type': 'string', 'minLength': 1},
                                 'checkpointId': {'type': 'string', 'minLength': 1}}},
  'annotations': {'readOnlyHint': False, 'openWorldHint': False}},
 {'name': 'decide_task_handoff',
  'description': 'Approve or pause a pending handoff. Only the owner may decide.',
  'inputSchema': {'type': 'object',
                  'required': ['teamId', 'requestId', 'action'],
                  'additionalProperties': False,
                  'properties': {'teamId': {'type': 'string', 'minLength': 1},
                                 'requestId': {'type': 'string', 'minLength': 1},
                                 'action': {'type': 'string',
                                            'enum': ['continue_once',
                                                     'remember_fallback',
                                                     'pause',
                                                     'cancel']}}},
  'annotations': {'readOnlyHint': False, 'openWorldHint': False}},
 {'name': 'list_task_handoffs',
  'description': 'List handoff requests awaiting or recording an owner decision.',
  'inputSchema': {'type': 'object',
                  'required': ['teamId'],
                  'additionalProperties': False,
                  'properties': {'teamId': {'type': 'string', 'minLength': 1}}},
  'annotations': {'readOnlyHint': True, 'openWorldHint': False}}]


def render():
    tools = copy.deepcopy(TEAM_TOOLS) + copy.deepcopy(NATIVE_TOOLS)
    by_name = {tool["name"]: tool for tool in tools}
    if len(by_name) != len(tools):
        raise ValueError("Duplicate Python team tool name")
    for name, override in NATIVE_OVERRIDES.items():
        by_name[name].update(override)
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
