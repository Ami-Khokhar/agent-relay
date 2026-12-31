"""Wrapper-free CLI for submitting, polling, waiting on, and saving task outputs."""
import argparse
import json
import sys
from pathlib import Path
from urllib.parse import quote, urlencode

import mcp_server


def _read_input(args):
    sources = sum(bool(x) for x in (args.input is not None, args.input_file is not None, args.stdin))
    if sources != 1:
        raise ValueError("choose exactly one of --input, --input-file, or --stdin")
    if args.input is not None:
        text = args.input
    elif args.input_file is not None:
        text = Path(args.input_file).read_text(encoding="utf-8")
    else:
        text = sys.stdin.read()
    if not text:
        raise ValueError("task input must not be empty")
    return text


def _validate_wait_ms(wait_ms):
    if wait_ms is None:
        return None
    if wait_ms < 0:
        raise ValueError("--wait-ms must be 0 (immediate status) or a positive integer")
    return wait_ms


def _save_task_output(task, save_path):
    output = task.get("output")
    if output is None:
        status = task.get("status", "unknown")
        task_id = task.get("id", "<task-id>")
        raise ValueError(
            f"task {task_id} has no output yet (status={status}); wait with: "
            f"agent-relay tasks wait {task_id} --wait-ms 30000 --save-output {save_path}"
        )
    dest = Path(save_path)
    dest.parent.mkdir(parents=True, exist_ok=True)
    raw = output.encode("utf-8")
    tmp = dest.with_name(f".{dest.name}.tmp")
    tmp.write_bytes(raw)
    tmp.replace(dest)
    truncated = bool(task.get("outputTruncated"))
    if truncated:
        print(
            f"warning: saved output for task {task.get('id', '')} to {dest} is truncated at the adapter limit",
            file=sys.stderr,
        )
    return {
        "path": str(dest),
        "bytesWritten": len(raw),
        "truncated": truncated,
        "outputObjectId": task.get("outputObjectId"),
    }


def _timeout_for(wait_ms):
    if not wait_ms:
        return 15
    return max(15, (wait_ms // 1000) + 10)


def _fetch_task(base_url, task_id, wait_ms=None, include_output=True):
    params = {}
    if not include_output:
        params["includeOutput"] = "false"
    # waitMs=0 means immediate nonblocking status; omit waitMs on the wire so the
    # HTTP endpoint returns immediately without 400 invalid_wait.
    if wait_ms is not None and wait_ms > 0:
        params["waitMs"] = str(wait_ms)
    qs = ("?" + urlencode(params)) if params else ""
    path = f"/v1/tasks/{quote(task_id, safe='')}{qs}"
    return mcp_server._relay_request(base_url, path, timeout=_timeout_for(wait_ms))


def main(argv, base_url):
    parser = argparse.ArgumentParser(
        prog="agent-relay tasks",
        description=(
            "Preview, submit, poll, wait on, and save task outputs without a shell wrapper. "
            "Use --wait-ms 0 for immediate nonblocking status."
        ),
    )
    sub = parser.add_subparsers(dest="action", required=True)

    for name in ("preview", "submit"):
        p = sub.add_parser(name)
        p.add_argument("--agent", required=True, help="Registered agent ID")
        p.add_argument("--input", help="Inline task prompt")
        p.add_argument("--input-file", help="Read task prompt from a UTF-8 file")
        p.add_argument("--stdin", action="store_true", help="Read task prompt from stdin")
        p.add_argument("--cwd", help="Working directory for the worker")
        p.add_argument("--read-only", action="store_true", help="Request read-only execution")
        p.add_argument("--session-id", help="Optional session ID")
        p.add_argument("--request-id", help="Optional idempotency key")
        p.add_argument("--timeout-ms", type=int, help="Per-task execution timeout in ms")
        p.add_argument("--json", action="store_true", help="Compact JSON output")
        if name == "submit":
            p.add_argument(
                "--wait-ms",
                type=int,
                default=0,
                help="0 for immediate nonblocking submit (default), or >0 for bounded wait in ms",
            )
            p.add_argument("--save-output", help="Save completed task output to this file and report truncation")

    for name, default_wait in (("status", 0), ("wait", 30000)):
        p = sub.add_parser(name)
        p.add_argument("task_id", help="Task ID")
        p.add_argument(
            "--wait-ms",
            type=int,
            default=default_wait,
            help="0 for immediate nonblocking status, or >0 for bounded wait in ms",
        )
        p.add_argument("--no-output", action="store_true", help="Omit output body from status response")
        p.add_argument("--save-output", help="Save completed task output to this file and report truncation")
        p.add_argument("--json", action="store_true", help="Compact JSON output")

    p_save = sub.add_parser("save-output")
    p_save.add_argument("task_id", help="Task ID")
    p_save.add_argument("output_path", help="Destination file path")
    p_save.add_argument("--wait-ms", type=int, default=0, help="Optional bounded wait in ms before saving")
    p_save.add_argument("--json", action="store_true", help="Compact JSON output")

    args = parser.parse_args(argv)
    indent = None if args.json else 2

    if args.action in ("preview", "submit"):
        prompt = _read_input(args)
        body = {"agentId": args.agent, "input": prompt}
        if args.cwd:
            body["cwd"] = args.cwd
        if args.read_only:
            body["readOnly"] = True
        if args.session_id:
            body["sessionId"] = args.session_id
        if args.request_id:
            body["requestId"] = args.request_id
        if args.timeout_ms is not None:
            if args.timeout_ms < 1:
                raise ValueError("--timeout-ms must be positive")
            body["timeoutMs"] = args.timeout_ms

        if args.action == "preview":
            value = mcp_server._relay_request(base_url, "/v1/tasks/preview", method="POST", body=body)
            print(json.dumps(value, indent=indent))
            return 0

        wait_ms = _validate_wait_ms(args.wait_ms)
        if wait_ms and wait_ms > 0:
            body["waitMs"] = wait_ms
        task = mcp_server._relay_request(
            base_url,
            "/v1/tasks",
            method="POST",
            body=body,
            timeout=_timeout_for(wait_ms),
        )
        out = dict(task)
        if args.save_output:
            out["savedOutput"] = _save_task_output(task, args.save_output)
        print(json.dumps(out, indent=indent))
        return 0

    if args.action in ("status", "wait"):
        wait_ms = _validate_wait_ms(args.wait_ms)
        if args.save_output and args.no_output:
            raise ValueError("--save-output cannot be combined with --no-output")
        task = _fetch_task(base_url, args.task_id, wait_ms=wait_ms, include_output=not args.no_output)
        out = dict(task)
        if args.save_output:
            out["savedOutput"] = _save_task_output(task, args.save_output)
        print(json.dumps(out, indent=indent))
        return 0

    wait_ms = _validate_wait_ms(args.wait_ms)
    task = _fetch_task(base_url, args.task_id, wait_ms=wait_ms, include_output=True)
    saved = _save_task_output(task, args.output_path)
    saved["taskId"] = task.get("id", args.task_id)
    saved["status"] = task.get("status")
    print(json.dumps(saved, indent=indent))
    return 0
