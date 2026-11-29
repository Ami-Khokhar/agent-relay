#!/usr/bin/env python3
"""Storage for agent-artifacts: state directory, records, and HTML versions.

An artifact is one directory under the state root. ``artifact.json`` holds the
slug, title, origin and version history; each version is a numbered file under
``versions/``. Reads and writes are serialized across processes so two servers
pointed at one directory cannot drop each other's updates.
"""
from __future__ import annotations

import contextlib
import fcntl
import hashlib
import json
import os
import re
import secrets
import sys
import threading
import time
from datetime import datetime, timezone
from pathlib import Path

SLUG_RE = re.compile(r"[a-z0-9][a-z0-9-]{0,63}")
HANDLE_RE = re.compile(r"@[a-z0-9][a-z0-9._-]{0,39}")
OWNER = "@owner"


def _env(*names, default=None):
    for name in names:
        value = os.environ.get(name)
        if value is not None and value != "":
            return value
    return default


def _int_env(default, *names):
    raw = _env(*names)
    if raw is None:
        return default
    try:
        value = int(raw)
    except ValueError:
        sys.exit(f"{names[0]} must be an integer")
    if value <= 0:
        sys.exit(f"{names[0]} must be a positive integer")
    return value


HOST = _env("AGENT_ARTIFACTS_HOST", default="127.0.0.1")
PORT = _int_env(43126, "AGENT_ARTIFACTS_PORT")
# Artifact HTML is untrusted. Serving it from a second loopback port gives it a
# different origin, so it cannot read the review page's DOM or call the API
# through window.parent the way same-origin HTML can.
CONTENT_PORT = _int_env(PORT + 1, "AGENT_ARTIFACTS_CONTENT_PORT")
MAX_HTML = _int_env(8 * 1024 * 1024, "AGENT_ARTIFACTS_MAX_BYTES")
MAX_BODY = _int_env(16 * 1024 * 1024, "AGENT_ARTIFACTS_MAX_BODY_BYTES")
MAX_ARTIFACTS = _int_env(500, "AGENT_ARTIFACTS_MAX_COUNT")
LEASE_SECONDS = _int_env(30, "AGENT_ARTIFACTS_LEASE_SECONDS")

# Inline styles are what makes a self-contained artifact look like itself. The
# artifact is already isolated on its own origin, so allow them while keeping
# scripts same-origin and network access off.
ARTIFACT_CSP = (
    "default-src 'self' data: blob: https: http:; script-src 'self'; "
    "style-src 'self' 'unsafe-inline'; connect-src 'none'; "
    "frame-ancestors {origin}")

LOCK = threading.RLock()
_PROCESS_LOCK_FD = None
_PROCESS_LOCK_DEPTH = 0


@contextlib.contextmanager
def _process_lock():
    """Advisory lock shared by every process on this state directory."""
    global _PROCESS_LOCK_FD, _PROCESS_LOCK_DEPTH
    if _PROCESS_LOCK_DEPTH == 0:
        directory = state_dir()
        directory.mkdir(parents=True, exist_ok=True)
        _PROCESS_LOCK_FD = open(directory / ".lock", "a+")
        fcntl.flock(_PROCESS_LOCK_FD, fcntl.LOCK_EX)
    _PROCESS_LOCK_DEPTH += 1
    try:
        yield
    finally:
        _PROCESS_LOCK_DEPTH -= 1
        if _PROCESS_LOCK_DEPTH == 0 and _PROCESS_LOCK_FD is not None:
            fcntl.flock(_PROCESS_LOCK_FD, fcntl.LOCK_UN)
            _PROCESS_LOCK_FD.close()
            _PROCESS_LOCK_FD = None


@contextlib.contextmanager
def guard():
    """In-process mutex plus the cross-process lock, in that order."""
    with LOCK:
        with _process_lock():
            yield


def state_dir() -> Path:
    raw = _env("AGENT_ARTIFACTS_DIR", "A2A_ARTIFACTS_DIR")
    if raw:
        return Path(raw).expanduser()
    base = _env("XDG_STATE_HOME", default=str(Path.home() / ".local" / "state"))
    return Path(base) / "agent-relay" / "artifacts"


def now_iso(timestamp=None) -> str:
    moment = datetime.fromtimestamp(timestamp, timezone.utc) if timestamp else datetime.now(timezone.utc)
    return moment.isoformat(timespec="seconds").replace("+00:00", "Z")


def norm_handle(value, default=OWNER):
    text = str(value or "").strip().lower()
    if not text:
        return default
    if not text.startswith("@"):
        text = "@" + text
    if not HANDLE_RE.fullmatch(text):
        raise ValueError(f"invalid handle: {value!r} (use @name with a-z, 0-9, dot, dash)")
    return text


def slugify(text: str) -> str:
    slug = re.sub(r"[^a-z0-9]+", "-", (text or "").lower()).strip("-")
    return slug[:48] or "artifact"


def write_json(path: Path, value) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + f".{os.getpid()}.tmp")
    with open(tmp, "w", encoding="utf-8") as handle:
        json.dump(value, handle, indent=2, ensure_ascii=False)
        handle.write("\n")
    os.replace(tmp, path)


def read_json(path: Path, default=None):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            return json.load(handle)
    except FileNotFoundError:
        return default
    except (OSError, ValueError):
        return default


def artifact_path(slug: str) -> Path:
    return state_dir() / slug / "artifact.json"


def normalize(artifact):
    """Fill fields introduced after an artifact was first written."""
    artifact.setdefault("origin", None)
    artifact.setdefault("sessions", [])
    artifact.setdefault("presence", {})
    return artifact


def load(slug: str):
    if not SLUG_RE.fullmatch(slug or ""):
        return None
    artifact = read_json(artifact_path(slug))
    if not isinstance(artifact, dict) or artifact.get("slug") != slug:
        return None
    return normalize(artifact)


def save(artifact) -> None:
    artifact["updated"] = now_iso()
    write_json(artifact_path(artifact["slug"]), artifact)


def all_artifacts():
    root = state_dir()
    if not root.is_dir():
        return []
    items = []
    for child in root.iterdir():
        if not child.is_dir():
            continue
        data = read_json(child / "artifact.json")
        if isinstance(data, dict) and data.get("slug") == child.name:
            items.append(normalize(data))
    items.sort(key=lambda item: item.get("updated") or "", reverse=True)
    return items


def unique_slug(base: str) -> str:
    taken = {item["slug"] for item in all_artifacts()}
    slug = base
    n = 2
    while slug in taken:
        slug = f"{base}-{n}"
        n += 1
    return slug


def version_file(slug: str, number: int) -> Path:
    return state_dir() / slug / "versions" / f"{number}.html"


def current_version(artifact) -> int:
    return max(item["n"] for item in artifact["versions"])


def read_version(slug: str, number: int):
    """Return one stored version, or None when the slug or number is unknown."""
    artifact = load(slug)
    if not artifact:
        return None
    if number not in [item["n"] for item in artifact["versions"]]:
        return None
    try:
        return version_file(slug, number).read_text(encoding="utf-8")
    except OSError:
        return None


def public_base() -> str:
    host = "127.0.0.1" if HOST in ("0.0.0.0", "::") else HOST
    return _env("AGENT_ARTIFACTS_PUBLIC_URL", default=f"http://{host}:{PORT}")


def content_base() -> str:
    host = "127.0.0.1" if HOST in ("0.0.0.0", "::") else HOST
    return _env("AGENT_ARTIFACTS_CONTENT_URL", default=f"http://{host}:{CONTENT_PORT}")


def publish(html: str, title=None, slug=None, note=None, handle=None, session=None, cwd=None):
    """Publish HTML as a new artifact, or a new version when ``slug`` exists."""
    if not isinstance(html, str) or not html.strip():
        raise ValueError("html is required")
    data = html.encode("utf-8")
    if len(data) > MAX_HTML:
        raise ValueError(f"artifact is larger than {MAX_HTML} bytes")
    clean_handle = norm_handle(handle) if handle else None
    with guard():
        artifact = load(slug) if slug else None
        if slug and not SLUG_RE.fullmatch(slug):
            raise ValueError("slug must match [a-z0-9][a-z0-9-]*")
        if artifact is None:
            if len(all_artifacts()) >= MAX_ARTIFACTS:
                raise ValueError(f"artifact limit reached ({MAX_ARTIFACTS})")
            name = slug or unique_slug(slugify(title or "artifact"))
            artifact = normalize({
                "slug": name,
                "title": title or name,
                "created": now_iso(),
                "updated": now_iso(),
                "versions": [],
            })
        number = (current_version(artifact) if artifact["versions"] else 0) + 1
        target = version_file(artifact["slug"], number)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(html, encoding="utf-8")
        if title:
            artifact["title"] = title
        artifact["versions"].append({
            "n": number,
            "created": now_iso(),
            "bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
            "note": note,
            "by": clean_handle,
        })
        origin_session = None
        if clean_handle:
            record = attach(artifact, clean_handle, session=session, cwd=cwd, role="origin")
            origin_session = record["id"]
            if artifact["origin"] is None or number == 1:
                artifact["origin"] = {
                    "handle": record["handle"], "session": origin_session,
                    "cwd": cwd, "at": now_iso(),
                }
        save(artifact)
        return {
            "slug": artifact["slug"],
            "title": artifact["title"],
            "version": number,
            "versions": len(artifact["versions"]),
            "url": f"{public_base()}/a/{artifact['slug']}",
            "rawBase": f"{content_base()}/a/{artifact['slug']}",
            "raw": f"{content_base()}/a/{artifact['slug']}/raw?v={number}",
            "bytes": len(data),
            "sha256": artifact["versions"][-1]["sha256"],
            "session": origin_session,
            "origin": artifact.get("origin"),
        }


def attach_find(artifact, handle, session):
    if not handle:
        return None
    handle = norm_handle(handle)
    for record in artifact["sessions"]:
        if session and record["id"] == session:
            return record
        if record["handle"] == handle and record["role"] == "origin":
            return record
    for record in artifact["sessions"]:
        if record["handle"] == handle:
            return record
    return None


def attach(artifact, handle, session=None, cwd=None, role="attached"):
    """Attach a session to an artifact. Idempotent for a handle without a session."""
    handle = norm_handle(handle)
    explicit = (session or "").strip()
    if explicit:
        for record in artifact["sessions"]:
            if record["id"] == explicit:
                if record["handle"] != handle:
                    raise ValueError(
                        f"session {explicit} is already attached as {record['handle']}")
                record["lastSeen"] = now_iso()
                if cwd:
                    record["cwd"] = cwd
                return record
        record = {"id": explicit, "handle": handle, "cwd": cwd, "role": role,
                  "attachedAt": now_iso(), "lastSeen": now_iso()}
        artifact["sessions"].append(record)
        return record
    for wanted in ("origin", "attached"):
        for record in artifact["sessions"]:
            if record["handle"] == handle and record["role"] == wanted:
                record["lastSeen"] = now_iso()
                if cwd:
                    record["cwd"] = cwd
                return record
    record = {"id": "s-" + secrets.token_hex(4), "handle": handle, "cwd": cwd, "role": role,
              "attachedAt": now_iso(), "lastSeen": now_iso()}
    artifact["sessions"].append(record)
    return record


def detach(artifact, *, handle=None, session=None):
    removed = []
    keep = []
    target_handle = norm_handle(handle) if handle else None
    for record in artifact["sessions"]:
        if (session and record["id"] == session) or (target_handle and record["handle"] == target_handle):
            removed.append(record)
            artifact["presence"].pop(record["handle"], None)
        else:
            keep.append(record)
    if not removed:
        raise KeyError(handle or session or "session")
    artifact["sessions"] = keep
    return removed


def heartbeat(artifact, handle, session=None, lease=None):
    handle = norm_handle(handle)
    record = attach_find(artifact, handle, session)
    if record is None:
        record = attach(artifact, handle, session=session)
    else:
        record["lastSeen"] = now_iso()
    seconds = LEASE_SECONDS if lease is None else max(2, min(int(lease), 300))
    until = time.time() + seconds
    artifact["presence"][handle] = {"session": record["id"], "leaseUntil": until,
                                    "lastSeen": now_iso(), "seconds": seconds}
    return artifact["presence"][handle]


def is_live(artifact, handle) -> bool:
    entry = artifact["presence"].get(handle)
    return bool(entry) and entry.get("leaseUntil", 0) > time.time()


def artifact_handles(artifact) -> list:
    handles = []
    for record in artifact["sessions"]:
        if record["handle"] not in handles:
            handles.append(record["handle"])
    return handles


def session_view(artifact):
    now = time.time()
    out = []
    for record in artifact["sessions"]:
        entry = artifact["presence"].get(record["handle"]) or {}
        live = is_live(artifact, record["handle"]) and entry.get("session") == record["id"]
        out.append({**record, "live": live,
                    "leaseUntil": entry.get("leaseUntil"),
                    "leaseLeft": max(0, int(entry.get("leaseUntil", 0) - now)) if live else 0})
    return out


def artifact_summary(artifact):
    origin = artifact.get("origin")
    handles = artifact_handles(artifact)
    slug = artifact["slug"]
    return {
        "slug": slug,
        "title": artifact["title"],
        "created": artifact["created"],
        "updated": artifact["updated"],
        "currentVersion": current_version(artifact),
        "versions": artifact["versions"],
        "openComments": 0,
        "totalComments": 0,
        "url": f"{public_base()}/a/{slug}",
        "rawBase": f"{content_base()}/a/{slug}",
        "origin": origin,
        "handles": handles,
        "sessions": session_view(artifact),
    }


def escape(value) -> str:
    return (str(value or "").replace("&", "&amp;").replace("<", "&lt;")
            .replace(">", "&gt;").replace('"', "&quot;"))


def index_page(artifacts) -> str:
    """Render the API origin's index of published artifacts."""
    rows = []
    for item in artifacts:
        rows.append(
            "<tr><td><a href=\"/a/{slug}\">{title}</a></td>"
            "<td class=\"num\">v{n}</td>"
            "<td class=\"muted\"><time datetime=\"{updated}\">{updated}</time></td></tr>".format(
                slug=escape(item["slug"]), title=escape(item["title"]),
                n=current_version(item), updated=escape(item["updated"]),
            )
        )
    body = "".join(rows) or '<tr><td colspan="3" class="muted">No artifacts yet.</td></tr>'
    return f"""<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Artifacts</title>
<style>
 :root{{--bg:#f7f7f4;--fg:#161816;--muted:#5f655d;--line:#d8dbd5;--card:#fff;--accent:#2a5db0}}
 @media (prefers-color-scheme:dark){{:root{{--bg:#0f1110;--fg:#e9ebe5;--muted:#98a094;
   --line:#2a2e28;--card:#171a16;--accent:#84aaee}}}}
 body{{margin:0;padding:28px 16px;background:var(--bg);color:var(--fg);
   font:15px/1.5 ui-serif,Georgia,serif}}
 .wrap{{max-width:900px;margin:0 auto}}
 h1{{font-size:1.4rem;margin:0 0 4px}}
 p.sub{{color:var(--muted);font-size:.85rem;margin:0 0 22px}}
 table{{border-collapse:collapse;width:100%;background:var(--card);border:1px solid var(--line);
   border-radius:8px;overflow:hidden;font:.9rem/1.4 ui-sans-serif,system-ui,sans-serif}}
 th,td{{text-align:left;padding:9px 12px;border-bottom:1px solid var(--line)}}
 th{{font-size:.72rem;text-transform:uppercase;letter-spacing:.06em;color:var(--muted)}}
 tr:last-child td{{border-bottom:none}}
 td.num{{text-align:right;font-variant-numeric:tabular-nums}}
 .muted{{color:var(--muted)}}
 td.muted{{white-space:nowrap}}
 a{{color:var(--accent)}}
</style></head><body><div class="wrap">
<h1>Artifacts</h1>
<p class="sub">Local pages published by coding agents. Artifacts are served from a
separate loopback origin from this index and the API.</p>
<table><thead><tr><th>Artifact</th><th>Version</th><th>Updated</th></tr></thead>
<tbody>{body}</tbody></table></div></body></html>"""
