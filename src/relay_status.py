"""Read-only, local overview for the relay owner."""
import json
import os
import sys
import time
from urllib.parse import urlencode

import artifact_cli
import mcp_server


def _request(base, path, deadline, **kwargs):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        return None
    try:
        return mcp_server._http_request(base, path, timeout=min(0.5, remaining), **kwargs)
    except (mcp_server.RelayError, ValueError, OSError):
        return None


def _owner_status(base, deadline):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        return None, None
    try:
        return mcp_server._http_request(base, "/v1/status", timeout=min(0.5, remaining)), None
    except mcp_server.RelayError as exc:
        return None, exc.status
    except (ValueError, OSError):
        return None, None


def snapshot(base):
    deadline = time.monotonic() + 2.0
    result = {"relay": "unavailable", "agents": None, "tasks": None,
              "sessions": None, "teams": None, "workflows": None,
              "delegation": None, "artifacts": None, "activity": None, "next_steps": []}
    # A status inspection must not contact a remote service or use owner credentials
    # from within a delegated or participant environment.
    restricted = mcp_server._worker_context() or "AGENT_RELAY_TEAM_TOKEN" in os.environ
    try:
        local = mcp_server._loopback(base)
    except ValueError:
        local = False
    if not local:
        result["relay"] = "non-local"
        result["next_steps"].append("Configure a local relay URL to inspect it.")
    else:
        health = _request(base, "/healthz", deadline, authorize=False)
        if health and health.get("ok") is True:
            result["relay"] = "running"
            if not restricted:
                status, status_code = _owner_status(base, deadline)
                if status is None:
                    result["relay"] = "owner overview unavailable"
                    if status_code == 404:
                        result["next_steps"].append("Restart the relay after updating to enable the owner overview.")
                    elif status_code in (401, 403):
                        result["next_steps"].append("Check the local relay owner credentials.")
                    else:
                        result["next_steps"].append("Check the local relay service and owner credentials.")
                else:
                    for key in ("agents", "tasks", "sessions", "teams", "workflows"):
                        result[key] = status.get(key) if type(status.get(key)) is int else None
                    result["activity"] = {key: status.get(key) if type(status.get(key)) is int else None
                                          for key in ("active", "queued")}
                scope = "?" + urlencode({"workspace": os.getcwd()})
                policy = _request(base, "/v1/delegation/policy" + scope, deadline)
                usage = _request(base, "/v1/delegation/usage" + scope, deadline)
                if policy is not None and usage is not None:
                    p = policy.get("policy")
                    p = p if isinstance(p, dict) else {}
                    result["delegation"] = {
                        "configured": policy.get("configured") is True,
                        "profile": p.get("profile") if p.get("profile") in ("conservative", "medium", "aggressive") else None,
                        "concurrency": p.get("concurrency") if type(p.get("concurrency")) is int else None,
                        "active": usage.get("active") if type(usage.get("active")) is int else None,
                        "max_tasks": p.get("maxTasks") if type(p.get("maxTasks")) is int else None,
                        "max_depth": p.get("maxDepth") if type(p.get("maxDepth")) is int else None,
                    }
                if result["agents"] == 0:
                    result["next_steps"].append("Configure an agent in the relay registry.")
        else:
            result["next_steps"].append("Start the local relay service, then run agent-relay status again.")
    if restricted:
        result["next_steps"].append("Run status in an owner environment for the full overview.")
    else:
        try:
            artifact_base = artifact_cli.base_url()
            if mcp_server._loopback(artifact_base):
                data = _request(artifact_base, "/v1/artifacts", deadline, authorize=False,
                                headers={"x-artifacts-client": "1"})
                items = data.get("artifacts") if data else None
                if isinstance(items, list):
                    result["artifacts"] = len(items)
        except (ValueError, SystemExit):
            pass
    return result


def main(argv, base):
    if argv not in ([], ["--json"]):
        print("usage: agent-relay status [--json]", file=sys.stderr)
        return 2
    value = snapshot(base)
    if argv:
        print(json.dumps(value))
    else:
        print("Relay: " + value["relay"])
        for key in ("agents", "tasks", "sessions", "teams", "workflows", "artifacts"):
            count = value[key]
            label = key.capitalize()
            print(f"{label}: {count if count is not None else 'unavailable'}")
        activity = value["activity"]
        if activity is not None:
            print(f"Activity: {activity['active']} active, {activity['queued']} queued")
        delegation = value["delegation"]
        if delegation is None:
            print("Delegation: unavailable")
        else:
            print("Delegation: " + (delegation["profile"] or "default") +
                  f", active {delegation['active']}/{delegation['concurrency']}")
        for step in value["next_steps"]:
            print("Next: " + step)
    return 0
