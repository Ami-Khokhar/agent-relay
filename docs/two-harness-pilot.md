# Local two-harness clarification pilot

**Question:** Can a reviewer finish a real review only after a worker in a different harness supplies a missing fact, with nobody forwarding either message?

This is a hands-on acceptance test, not evidence that any live harness pair has already passed. It tests addressed messages and automatic replacement attempts, not native session resume, push, remote access, or isolation between mutually untrusted agents.

## Prepare a disposable run

Use a dedicated trusted test account or environment, two distinct installed harnesses with already-approved access, and a fresh loopback Relay from this checkout. Do not use company code, a tunnel, an existing Relay state directory, production credentials, or new API credits. `cwd` and `allowedRoots` do not confine a process. See the [local security model](../README.md#local-security-model) and [worker MCP registration](../README.md#worker-mcp-registration).

In a terminal, create a small repository with a candidate change:

```sh
PILOT="$(mktemp -d "${TMPDIR:-/tmp}/relay-pilot.XXXXXX")"
PILOT="$(cd "$PILOT" && pwd -P)"
mkdir "$PILOT/toy"
git -C "$PILOT/toy" init -q
printf 'RETRY_LIMIT = 1\n' > "$PILOT/toy/retry_policy.py"
git -C "$PILOT/toy" add retry_policy.py
git -C "$PILOT/toy" -c user.name='Relay Pilot' -c user.email='pilot@example.invalid' \
  -c commit.gpgsign=false commit -qm 'Baseline retry limit'
printf 'RETRY_LIMIT = 2\n' > "$PILOT/toy/retry_policy.py"
git -C "$PILOT/toy" diff
```

Create a separate registry at `$PILOT/agents.json` with two entries, one per trusted harness. Use the [example registry](../config/agents.example.json) as a starting point. Set both working directories and allowed roots to the absolute toy path. Both must use spawned `command` or `stdio` adapters, `communication: "poll"`, and a configured [read-only profile](../README.md#read-only-tasks). Keep the actual harness names and versions for the result. Make sure the reviewer can inspect the working-tree diff without writing it.

### Example pair: Claude Code builder, Codex reviewer (macOS)

These local command wrappers must be configured **before** dispatch and load the **current** task's `AGENT_RELAY_MCP_CONFIG` on every invocation, including replacements. Set each registry entry's `command` to the absolute path to its launcher, with no extra arguments. On macOS, use `"readOnly": {"sandbox": true, "inputSeparator": "--"}` for the Claude Code example and `"readOnly": {"args": ["--relay-read-only"], "inputSeparator": "--"}` for the Codex example. The launcher requires this marker followed by the separator, then selects Codex’s own read-only mode. Do not enable Relay’s sandbox for Codex on macOS: the two sandboxes cannot be nested. Codex’s own read-only mode is not evidence that Relay’s file, credential, or process isolation applies; use only the dedicated trusted test account and stop if either wrapper cannot enforce its intended read-only mode. Make the launchers executable and keep them outside the toy repo. If the binaries are not on the Relay process's PATH, substitute your approved absolute executable paths.

Claude Code launcher:

```sh
#!/bin/sh
exec claude --print --strict-mcp-config --mcp-config "${AGENT_RELAY_MCP_CONFIG:?}" "$@"
```

Codex launcher (requires a CLI supporting `mcp_servers.*.env_vars` and the flags below):

```python
#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys

names = ("AGENT_RELAY_URL", "AGENT_RELAY_TEAM_TOKEN",
         "AGENT_RELAY_TEAM_ID", "AGENT_RELAY_TEAM_PARTICIPANT_ID")
try:
    config = Path(os.environ["AGENT_RELAY_MCP_CONFIG"]).read_text(encoding="utf-8")
    server = json.loads(config)["mcpServers"]["agent-relay"]
    command, args = server["command"], server["args"]
    if not Path(command).is_absolute() or not Path(args[0]).is_absolute():
        raise ValueError("expected absolute MCP paths")
    env = {**os.environ, **{name: server["env"][name] for name in names}}
except (KeyError, IndexError, TypeError, ValueError, OSError):
    raise SystemExit("Relay participant MCP configuration unavailable or invalid")

if len(sys.argv) != 4 or sys.argv[1:3] != ["--relay-read-only", "--"]:
    raise SystemExit("Expected the Relay read-only marker and one task input")

prefix = "mcp_servers.agent-relay."
os.execvpe("codex", [
    "codex", "-c", prefix + "command=" + json.dumps(command),
    "-c", prefix + "args=" + json.dumps(args),
    "-c", prefix + "env_vars=" + json.dumps(names),
    "exec", "--ignore-user-config", "--ephemeral", "--sandbox", "read-only",
    "--", sys.argv[3],
], env)
```

The MCP server's interpreter and script path come from the file Relay created, not a guessed path. Codex receives only environment **names** in its options; token values are inherited by the MCP process, never in argv or saved in a shared MCP registry. Set a dedicated, already authenticated Codex profile if needed. For a custom `CODEX_HOME`, add that variable name to the Codex entry’s `inheritEnv` (or set its non-secret path in that entry’s `env`); exporting it in the owner shell alone is not enough. Confirm installed CLI support and report any launch, auth, or MCP blocker. The Codex options were checked offline; the pair has not been run with live models here. Never register MCP or copy credentials by hand during the run.

From the Relay checkout, start a separate server in the foreground using an unused loopback port (example below). Point the owner's tools at this instance and token file, not the installed service.

```sh
env -u AGENT_RELAY_TOKEN -u A2A_RELAY_TOKEN AGENT_RELAY_HOST=127.0.0.1 AGENT_RELAY_PORT=43134 \
  A2A_AGENTS_FILE="$PILOT/agents.json" AGENT_RELAY_AGENTS_FILE="$PILOT/agents.json" \
  AGENT_RELAY_STATE_DIR="$PILOT/state" AGENT_RELAY_TOKEN_FILE="$PILOT/owner-token" \
  python3 src/server.py
```

## Dispatch once and observe

1. Create a team with run-local IDs `builder` and `reviewer`, each mapped to its own configured harness. In the exploration phase create both assignments with purpose `research` (the review is read-only and no new implementation is required). Use the [team-board instructions](team-board.md) for tool names and dispatch.
2. Give only `builder` the contract in its private assignment: “You are the implementer's representative. For this run the agreed retry limit is **three**. On initial dispatch, report only that you are available for clarification; do not give the limit yet. On later turns read your own Relay inbox. If the reviewer asks, acknowledge the question and reply directly to the reviewer in the original thread using an `advice` message.”
3. Give `reviewer` this assignment, **without** the contract: “Review the toy working-tree diff. You cannot decide if the candidate meets the contract without knowing the agreed retry limit. Read your own Relay inbox. If the builder hasn't supplied it there, post a `question` to builder with your own assignment ID, ask for the agreed limit, and exit the turn reporting BLOCKED, not a verdict. If builder replied, acknowledge the reply, compare its value against the actual code, and return a verdict with path, candidate value, expected value and what to fix.”
4. Dispatch builder first; once its availability attempt completes, dispatch reviewer. After that, do **not** dispatch again, post, answer, forward, paste prompts, or register MCP by hand. Until both replacements finish, observe only the owner-authenticated `GET /v1/teams/{teamId}/attempts` (or wait without polling). The attempts endpoint only reads. Reading the team run also refreshes attempt status, but it never starts a replacement: only a message post and Relay's own two-second reconciler wake a participant, so a run or board read cannot fake the automatic-wake check. Once both replacements finish, inspect the board and task output. A bounded timeout or missing transition is a failure, not a verdict.

## What to record

- **Pass:** reviewer initially says BLOCKED. Its addressed question and builder's addressed answer share a thread ID. Builder acknowledges the question, reviewer acknowledges the answer; each has a completed replacement attempt whose `request_id` begins with `wake:` (show both attempt IDs; they are not resumed sessions). The review returns **request changes** on `retry_policy.py`, actual `2`, expected `3`, without any owner relay or second dispatch. Repeat in a fresh run where the private contract is **two**: the same code should then pass. This rules out a canned rejection.
- **Fail:** missing auth/MCP tools, non-addressed or unread messages, only a human-triggered retry gets a verdict, or a verdict appears without receipt of the builder's answer. Record the first missing transition, attempt statuses and the harness versions. To check the unavailable-builder case separately, use a trusted disposable adapter setup where the builder's replacement cannot start; the question should remain unanswered and no valid review should be recorded. Report that case independently from the happy path.
- Record the Relay commit, OS, harness names/versions, IDs, timing, and short verdict. Share only sanitized results; never include raw configs, logs with credentials, or full home-directory paths. Stop the dedicated Relay and remove only its disposable pilot directory when done.

## Automated baseline (no model calls)

```sh
PYTHONPATH=test python3 -m unittest \
  test_team_execution_api.TeamExecutionAPI.test_command_and_stdio_workers_clarify_over_mcp_without_owner_relay
```

The scripted children launch across two adapter contracts and use real MCP processes. They prove Relay's deterministic delivery and wake wiring, not CLI registration, model behavior, or a live pilot pass.
