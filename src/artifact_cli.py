#!/usr/bin/env python3
"""Command line client for agent-artifacts.

Publish an HTML file, get a review URL, and inspect what has been published.

    python3 src/artifact_cli.py publish report.html --title "Q4 review"
    python3 src/artifact_cli.py list
    python3 src/artifact_cli.py show q4-review

The CLI starts the server on demand when the URL is loopback. Every command
prints human text by default and JSON with ``--json``.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import secrets
import subprocess
import sys
import time
from pathlib import Path
from urllib import error as urlerror
from urllib import request as urlrequest
from urllib.parse import quote, urlsplit

SERVER = Path(__file__).resolve().parent / "artifact_server.py"
HANDLE_OK = re.compile(r"@[a-z0-9][a-z0-9._-]{0,39}")


# ---------------------------------------------------------------- environment


def base_url() -> str:
    return (os.environ.get("AGENT_ARTIFACTS_URL") or "http://127.0.0.1:43126").rstrip("/")


def state_root() -> Path:
    explicit = os.environ.get("AGENT_ARTIFACTS_DIR") or os.environ.get("A2A_ARTIFACTS_DIR")
    if explicit:
        return Path(explicit).expanduser()
    base = Path(os.environ.get("XDG_STATE_HOME") or Path.home() / ".local" / "state")
    return base / "agent-relay" / "artifacts"


def guess_agent() -> str:
    explicit = os.environ.get("AI_AGENT") or os.environ.get("AGENT_NAME")
    if explicit:
        return explicit.lower()
    if os.environ.get("CLAUDECODE") or os.environ.get("CLAUDE_CODE_ENTRYPOINT"):
        return "claude"
    if os.environ.get("CODEX_SANDBOX") or os.environ.get("CODEX_HOME"):
        return "codex"
    if os.environ.get("OPENCODE"):
        return "opencode"
    if os.environ.get("PI_SESSION_ID") or os.environ.get("PI_CODING_AGENT"):
        return "pi"
    return "agent"


def guess_model() -> str:
    for name in ("AGENT_ARTIFACTS_MODEL", "PI_MODEL", "CLAUDE_MODEL", "ANTHROPIC_MODEL",
                 "OPENAI_MODEL", "CODEX_MODEL", "GEMINI_MODEL"):
        value = os.environ.get(name)
        if value:
            return value
    return ""


def normalize_handle(value) -> str:
    text = str(value or "").strip().lower()
    if not text:
        raise SystemExit("artifact: a handle is required, e.g. --as @codex")
    if not text.startswith("@"):
        text = "@" + text
    if not HANDLE_OK.fullmatch(text):
        raise SystemExit(f"artifact: invalid handle {value!r}; use @name with a-z, 0-9, dot, dash")
    return text


def guess_handle() -> str:
    explicit = os.environ.get("AGENT_ARTIFACTS_AS")
    if explicit:
        return normalize_handle(explicit)
    agent = re.sub(r"[^a-z0-9]+", "-", guess_agent()).strip("-") or "agent"
    family = re.sub(r"[^a-z0-9]+", "-", guess_model().split("-")[0].lower()).strip("-")
    handle = f"{agent}-{family}" if family and family != agent else agent
    return normalize_handle(handle)


def guess_session() -> str:
    for name in ("AGENT_ARTIFACTS_SESSION", "PI_SESSION_ID", "CLAUDE_SESSION_ID",
                 "CODEX_SESSION_ID", "OPENCODE_SESSION_ID"):
        value = os.environ.get(name)
        if value:
            return value
    return ""


# ---------------------------------------------------------------------- http


def call(method: str, path: str, payload=None, timeout=30):
    data = None if payload is None else json.dumps(payload).encode("utf-8")
    request = urlrequest.Request(base_url() + path, data=data, method=method)
    request.add_header("x-artifacts-client", "1")
    if data is not None:
        request.add_header("content-type", "application/json")
    try:
        with urlrequest.urlopen(request, timeout=timeout) as response:
            body = response.read().decode("utf-8")
            return json.loads(body) if body else {}
    except urlerror.HTTPError as exc:
        raw = exc.read().decode("utf-8", "replace")
        try:
            parsed = json.loads(raw)
        except ValueError:
            parsed = {"error": raw}
        raise SystemExit(f"artifact: {exc.code} {parsed.get('error')}"
                         + (f": {parsed.get('message')}" if parsed.get("message") else ""))
    except (urlerror.URLError, ConnectionError, TimeoutError) as exc:
        raise SystemExit(f"artifact: cannot reach {base_url()} ({exc}). "
                         "Start it with: python3 src/artifact_server.py")


def healthy(timeout=1.0) -> bool:
    try:
        with urlrequest.urlopen(base_url() + "/healthz", timeout=timeout) as response:
            return response.status == 200
    except Exception:  # noqa: BLE001 - any failure means "not up"
        return False


def ensure_server(allow_start=True):
    if healthy():
        return
    parsed = urlsplit(base_url())
    if not allow_start or parsed.hostname not in ("127.0.0.1", "localhost", "::1"):
        raise SystemExit(f"artifact: {base_url()} is not running")
    port = parsed.port or 43126
    log_path = state_root() / "server.log"
    log_path.parent.mkdir(parents=True, exist_ok=True)
    with open(log_path, "ab") as log:
        subprocess.Popen(
            [sys.executable, str(SERVER)],
            stdin=subprocess.DEVNULL, stdout=log, stderr=log,
            env={**os.environ, "AGENT_ARTIFACTS_PORT": str(port),
                 "AGENT_ARTIFACTS_HOST": parsed.hostname or "127.0.0.1"},
            start_new_session=True,
        )
    deadline = time.time() + 8
    while time.time() < deadline:
        if healthy(0.4):
            return
        time.sleep(0.1)
    tail = ""
    try:
        lines = log_path.read_text(encoding="utf-8", errors="replace").strip().splitlines()
        tail = "\n".join(lines[-6:])
    except OSError:
        pass
    hint = ""
    if "Address already in use" in tail:
        hint = (f"\nport {port} is taken; set AGENT_ARTIFACTS_PORT or AGENT_ARTIFACTS_URL "
                "to a free port")
    raise SystemExit(f"artifact: server did not start{hint}\n{tail}")


# ------------------------------------------------------------------- printing


def emit(value, as_json, human):
    if as_json:
        print(json.dumps(value, indent=2, ensure_ascii=False))
    else:
        print(human(value))


# ------------------------------------------------------------------- commands


def cmd_publish(args):
    path = Path(args.file).expanduser()
    if not path.is_file():
        raise SystemExit(f"artifact: no such file: {path}")
    html = path.read_text(encoding="utf-8", errors="replace")
    ensure_server()
    handle = normalize_handle(args.as_) if args.as_ else guess_handle()
    session = args.session or guess_session() or "s-" + secrets.token_hex(4)
    payload = {"html": html, "as": handle, "session": session, "cwd": os.getcwd()}
    if args.title:
        payload["title"] = args.title
    if args.slug:
        payload["slug"] = args.slug
    if args.note:
        payload["note"] = args.note
    result = call("POST", "/v1/publish", payload, timeout=90)
    emit(result, args.json, lambda r: (
        f"published v{r['version']} · {r['slug']} · as {handle}\n"
        f"review: {r['url']}\n"
        f"raw:    {r['raw']}"))


def cmd_list(args):
    ensure_server()
    data = call("GET", "/v1/artifacts")
    items = data.get("artifacts") or []
    emit(data, args.json, lambda d: "\n".join(
        f"{item['slug']:<30} v{item['currentVersion']:<3} "
        f"{' '.join(item.get('handles') or []) or '-'}  {item['title']}"
        for item in items) or "no artifacts yet")


def cmd_map(args):
    ensure_server()
    data = call("GET", "/v1/artifacts")
    items = data.get("artifacts") or []
    emit(data, args.json, lambda d: "\n\n".join(
        f"{item['slug']}  v{item['currentVersion']}  {item['title']}\n"
        f"review: {item['url']}\n"
        f"origin: {(item.get('origin') or {}).get('handle', '-')}"
        for item in items) or "no artifacts yet")


def cmd_show(args):
    ensure_server()
    artifact = call("GET", "/v1/artifacts/" + quote(args.slug))
    emit(artifact, args.json, lambda a: "\n".join(
        [f"{a['title']}  ({a['slug']})  v{a['currentVersion']}",
         f"review: {a['url']}",
         f"origin: {(a.get('origin') or {}).get('handle', '-')}",
         "versions:"]
        + [f"  v{v['n']}  {v['created']}  {v['bytes']} bytes  {v['sha256'][:12]}"
           + (f"  by {v['by']}" if v.get("by") else "")
           for v in a["versions"]]))


# --------------------------------------------------------------------- parser


def build_parser():
    parser = argparse.ArgumentParser(prog="artifact", description=__doc__.strip().splitlines()[0])
    parser.add_argument("--json", action="store_true", help="machine-readable output")
    # Agents write --json after the subcommand as often as before it, so accept both.
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument("--json", action="store_true", default=argparse.SUPPRESS,
                        help="machine-readable output")
    common.add_argument("--as", dest="as_", help="agent handle, e.g. @codex")
    common.add_argument("--session", help="session id; one is derived when omitted")
    subparsers = parser.add_subparsers(dest="command", required=True)

    def add(name, **kwargs):
        return subparsers.add_parser(name, parents=[common], **kwargs)

    publish = add("publish", help="publish an HTML file as a reviewable artifact")
    publish.add_argument("file")
    publish.add_argument("--title")
    publish.add_argument("--slug", help="reuse a slug to publish a new version")
    publish.add_argument("--note", help="why this version exists")
    publish.set_defaults(func=cmd_publish)

    listing = add("list", help="list artifacts")
    listing.set_defaults(func=cmd_list)

    mapping = add("map", help="artifacts with their origin and review URL")
    mapping.set_defaults(func=cmd_map)

    show = add("show", help="show one artifact and its versions")
    show.add_argument("slug")
    show.set_defaults(func=cmd_show)
    return parser


def main(argv=None):
    parser = build_parser()
    args = parser.parse_args(argv)
    return args.func(args) or 0


if __name__ == "__main__":
    raise SystemExit(main())
