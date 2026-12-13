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

import messages

SLUG_RE = re.compile(r"[a-z0-9][a-z0-9-]{0,63}")
HANDLE_RE = re.compile(r"@[a-z0-9](?:[a-z0-9._-]{0,38}[a-z0-9])?")
MENTION_RE = re.compile(r"(?<![\w@])@([a-z0-9](?:[a-z0-9._-]{0,38}[a-z0-9])?)", re.IGNORECASE)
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
MAX_WAIT = _int_env(600, "AGENT_ARTIFACTS_MAX_WAIT_SECONDS")
MAX_COMMENT = _int_env(20_000, "AGENT_ARTIFACTS_MAX_COMMENT_CHARS")

# Inline styles are what makes a self-contained artifact look like itself. The
# artifact is already isolated on its own origin, so allow them while keeping
# scripts same-origin and every network path off: `default-src` has no remote
# schemes, so images, stylesheets, media and beacons cannot leave the machine.
ARTIFACT_CSP = (
    "default-src 'self' data: blob:; script-src 'self'; "
    "style-src 'self' 'unsafe-inline'; connect-src 'none'; "
    "form-action 'none'; frame-ancestors {origin}")

# The review page is static markup with its own inline style and script. It may
# talk to this origin's API and frame exactly one artifact on the content
# origin; nothing else is reachable from it.
REVIEW_CSP = (
    "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; "
    "img-src 'self' data:; connect-src 'self'; frame-src {content}; "
    "base-uri 'none'; form-action 'none'; frame-ancestors 'none'")

VERSION_HINT = "<!-- injected by agent-artifacts -->"


def inject_overlay(html: str, slug: str, version: int) -> str:
    """Insert the review overlay before ``</body>`` exactly once.

    Config travels on the tag, not in an inline script, so the page needs no
    'unsafe-inline' and the artifact keeps a strict CSP.
    """
    if VERSION_HINT in html:
        return html
    snippet = (
        f'\n{VERSION_HINT}\n<script src="/_artifacts/overlay.js" '
        f'data-slug="{slug}" data-version="{int(version)}" '
        f'data-parent="{public_base()}"></script>\n'
    )
    match = re.search(r"</body\s*>", html, re.IGNORECASE)
    if match:
        return html[: match.start()] + snippet + html[match.start():]
    return html + snippet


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
        handle = open(directory / ".lock", "a+")
        try:
            fcntl.flock(handle, fcntl.LOCK_EX)
        except BaseException:
            handle.close()
            raise
        _PROCESS_LOCK_FD = handle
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


_MESSAGE_STORE = None
_MESSAGE_STORE_PATH = None


def message_store():
    """The one message database for this state directory, opened lazily."""
    global _MESSAGE_STORE, _MESSAGE_STORE_PATH
    path = state_dir() / "messages.sqlite3"
    if _MESSAGE_STORE is None or _MESSAGE_STORE_PATH != path:
        path.parent.mkdir(parents=True, exist_ok=True)
        _MESSAGE_STORE = messages.MessageStore(path)
        _MESSAGE_STORE_PATH = path
    return _MESSAGE_STORE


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


def mentions(text) -> list:
    """Handles named with @ in free text, in first-seen order."""
    seen = []
    for match in MENTION_RE.finditer(str(text or "")):
        handle = "@" + match.group(1).lower()
        if handle != OWNER and handle not in seen and HANDLE_RE.fullmatch(handle):
            seen.append(handle)
    return seen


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
    origin = artifact.get("origin") or {}
    if origin.get("handle") and origin.get("session"):
        if not any(record.get("id") == origin["session"] for record in artifact["sessions"]):
            # Older records predate ``sessions``; keep their origin handle routable.
            artifact["sessions"].insert(0, {
                "id": origin["session"], "handle": origin["handle"],
                "cwd": origin.get("cwd"), "role": "origin",
                "attachedAt": origin.get("at") or artifact.get("created") or now_iso(),
                "lastSeen": origin.get("at") or artifact.get("created") or now_iso(),
            })
    artifact.setdefault("comments", [])
    artifact.setdefault("nextSeq", 1 + max([c.get("seq", 0) for c in artifact["comments"]] or [0]))
    for comment in artifact["comments"]:
        comment.setdefault("to", [])
        comment.setdefault("claims", {})
        comment.setdefault("replies", [])
    return artifact


def _epoch(value):
    if isinstance(value, (int, float)):
        return float(value)
    if not value:
        return None
    text = str(value).strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        return datetime.fromisoformat(text).timestamp()
    except ValueError:
        return None


def _comment_data(comment):
    data = {
        "version": comment.get("version"),
        "anchor": comment.get("anchor"),
        "status": comment.get("status") or "open",
        "to": list(comment.get("to") or []),
    }
    for key in ("resolvedBy", "resolvedAt"):
        if key in comment:
            data[key] = comment[key]
    return data


def _import_comments(artifact):
    comments = [item for item in (artifact.get("comments") or [])
                if isinstance(item, dict) and item.get("id")]
    if not comments:
        return
    store = message_store()
    slug = artifact["slug"]
    existing = {item["id"] for item in store.list_context("artifact", slug)}
    fresh = [item for item in comments if item["id"] not in existing]
    for comment in fresh:
        targets = list(comment.get("to") or [])
        store.append("artifact", slug, comment.get("author") or OWNER, "comment",
                     comment.get("body") or "", recipients=targets,
                     data=_comment_data(comment), created=_epoch(comment.get("created")),
                     id=comment["id"], seq=comment.get("seq"))
        if comment.get("status") == "resolved":
            store.resolve(comment["id"])
            continue
        for handle, claim in (comment.get("claims") or {}).items():
            if handle in targets:
                store.claim(comment["id"], handle, session=claim.get("session"),
                            until=claim.get("until"))
            else:
                store.claim_into(comment["id"], handle, session=claim.get("session"),
                                 until=claim.get("until"))
    for comment in comments:
        for item in comment.get("replies") or []:
            if not isinstance(item, dict) or not item.get("id") or item["id"] in existing:
                continue
            author = item.get("author") or "@agent"
            store.append("artifact", slug, author, "reply", item.get("body") or "",
                         thread_id=comment["id"], data={"author": author},
                         created=_epoch(item.get("created")), id=item["id"])
            existing.add(item["id"])


def ensure_migrated(artifact):
    if artifact.get("commentsMigrated") or not artifact.get("comments"):
        return artifact
    with guard():
        fresh = read_json(artifact_path(artifact["slug"]))
        if not isinstance(fresh, dict) or fresh.get("slug") != artifact["slug"]:
            return artifact
        fresh = normalize(fresh)
        if not fresh.get("commentsMigrated"):
            _import_comments(fresh)
            fresh["commentsMigrated"] = True
            save(fresh, touch=False)
        return fresh


def load(slug: str):
    if not SLUG_RE.fullmatch(slug or ""):
        return None
    artifact = read_json(artifact_path(slug))
    if not isinstance(artifact, dict) or artifact.get("slug") != slug:
        return None
    if not isinstance(artifact.get("versions"), list) or not artifact["versions"]:
        return None
    return ensure_migrated(normalize(artifact))


def save(artifact, touch=True) -> None:
    """Persist an artifact; presence-only updates leave ``updated`` alone."""
    if touch:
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
        if not isinstance(data, dict) or data.get("slug") != child.name:
            continue
        if not isinstance(data.get("versions"), list) or not data["versions"]:
            continue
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
    return max((item.get("n", 0) for item in artifact.get("versions") or []), default=0)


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


def served_version(slug: str, requested=None):
    """Return ``(html, number)`` for a served page, or ``(None, None)``.

    ``requested`` is the raw ``?v=`` value: empty means the current version and
    a non-integer raises ``ValueError`` so the route can answer 400.
    """
    artifact = load(slug)
    if not artifact:
        return None, None
    try:
        number = int(requested or 0) or current_version(artifact)
    except (TypeError, ValueError):
        raise ValueError("invalid_version") from None
    return read_version(slug, number), number


def _url_host() -> str:
    host = "127.0.0.1" if HOST in ("0.0.0.0", "::") else HOST
    # IPv6 literals are only valid in a URL when bracketed.
    return f"[{host}]" if ":" in host else host


def allow_remote() -> bool:
    return _env("AGENT_ARTIFACTS_ALLOW_REMOTE") == "1"


def public_base() -> str:
    return _env("AGENT_ARTIFACTS_PUBLIC_URL", default=f"http://{_url_host()}:{PORT}")


def content_base() -> str:
    return _env("AGENT_ARTIFACTS_CONTENT_URL", default=f"http://{_url_host()}:{CONTENT_PORT}")


def publish(html: str, title=None, slug=None, note=None, handle=None, session=None, cwd=None):
    """Publish HTML as a new artifact, or a new version when ``slug`` exists."""
    if not isinstance(html, str) or not html.strip():
        raise ValueError("html is required")
    if slug is not None and not isinstance(slug, str):
        raise ValueError("slug must be a string")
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
        origin_session = None
        if clean_handle:
            record = attach(artifact, clean_handle, session=session, cwd=cwd, role="origin")
            origin_session = record["id"]
            if artifact["origin"] is None or number == 1:
                artifact["origin"] = {
                    "handle": record["handle"], "session": origin_session,
                    "cwd": cwd, "at": now_iso(),
                }
        artifact["versions"].append({
            "n": number,
            "created": now_iso(),
            "bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
            "note": note,
            "by": clean_handle,
            # v2+ can publish from a new session; record it so callers that wait
            # on the returned id are waiting on an attached session.
            "session": origin_session,
        })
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
    if session:
        for record in artifact["sessions"]:
            if record["id"] == session:
                # An explicit session only matches the handle that owns it.
                return record if record["handle"] == handle else None
        return None
    for record in artifact["sessions"]:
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
            entry = artifact["presence"].get(record["handle"]) or {}
            if target_handle or entry.get("session") == record["id"]:
                artifact["presence"].pop(record["handle"], None)
        else:
            keep.append(record)
    if not removed:
        raise KeyError(handle or session or "session")
    artifact["sessions"] = keep
    return removed


def lease_seconds(lease=None) -> int:
    """Clamp a requested lease, or fall back to the configured default."""
    return LEASE_SECONDS if lease is None else max(2, min(int(lease), 300))


def heartbeat(artifact, handle, session=None, lease=None):
    handle = norm_handle(handle)
    record = attach_find(artifact, handle, session)
    if record is None:
        record = attach(artifact, handle, session=session)
    else:
        record["lastSeen"] = now_iso()
    seconds = lease_seconds(lease)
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


def add_comment(slug, body, author="owner", version=None, anchor=None, to=None):
    if not isinstance(body, str):
        raise ValueError("body must be a string")
    body = body.strip()
    if not body:
        raise ValueError("body is required")
    if len(body) > MAX_COMMENT:
        raise ValueError(f"comment is longer than {MAX_COMMENT} characters")
    with guard():
        artifact = load(slug)
        if artifact is None:
            raise KeyError(slug)
        number = version if isinstance(version, int) and version > 0 else current_version(artifact)
        if number not in [item["n"] for item in artifact["versions"]]:
            number = current_version(artifact)
        clean_anchor = None
        if isinstance(anchor, dict):
            clean_anchor = {
                "selector": str(anchor.get("selector") or "")[:600],
                "quote": str(anchor.get("quote") or "")[:300],
                "x": anchor.get("x") if isinstance(anchor.get("x"), (int, float)) else 0.5,
                "y": anchor.get("y") if isinstance(anchor.get("y"), (int, float)) else 0.5,
            }
        if isinstance(to, str):
            to = [to]
        if to is not None and not isinstance(to, (list, tuple)):
            raise ValueError("to must be a list of handles")
        targets = []
        for value in (to or []):
            if not isinstance(value, str):
                raise ValueError("to must be a list of handles")
            handle = norm_handle(value)
            if handle != OWNER and handle not in targets:
                targets.append(handle)
        for handle in mentions(body):
            if handle not in targets:
                targets.append(handle)
        if not targets:
            # Unaddressed feedback belongs to the agent that published it; anyone
            # else gets it by being named, or by asking for everything.
            handles = artifact_handles(artifact)
            origin_handle = (artifact.get("origin") or {}).get("handle")
            targets = [origin_handle] if origin_handle else handles
        data = {
            "version": number,
            "anchor": clean_anchor,
            "status": "open",
            "to": targets,
        }
        store = message_store()
        stored = store.append("artifact", slug, norm_handle(author, default=OWNER), "comment",
                              body, recipients=targets, data=data,
                              id="c" + secrets.token_hex(8))
        save(artifact)
        return with_delivery(artifact, store.message(stored["id"]))


def _live_claims(message_id, now):
    claims = {}
    for row in message_store().deliveries(message_id):
        if row["state"] == messages.CLAIMED and (row["claimed_until"] or 0) > now:
            claims[row["recipient"]] = {
                "session": row["session"],
                "at": now_iso((row["claimed_until"] or now) - LEASE_SECONDS),
                "until": row["claimed_until"],
            }
    return claims


def _reply_views(artifact, thread_id):
    views = []
    for reply in message_store().thread("artifact", artifact["slug"], thread_id):
        if reply["kind"] != "reply":
            continue
        data = reply.get("data") or {}
        views.append({"id": reply["id"], "author": data.get("author") or reply["sender"],
                      "body": reply["body"], "created": now_iso(reply["created"])})
    return views


def with_delivery(artifact, comment):
    """Attach where a comment stands for each addressed agent."""
    data = comment.get("data") or {}
    status = data.get("status") or "open"
    to = list(data.get("to") or [])
    now = time.time()
    claims = _live_claims(comment["id"], now)
    view = {
        "id": comment["id"],
        "seq": comment["seq"],
        "version": data.get("version"),
        "author": comment["sender"],
        "body": comment["body"],
        "anchor": data.get("anchor"),
        "status": status,
        "created": now_iso(comment["created"]),
        "to": to,
        "claims": claims,
        "replies": _reply_views(artifact, comment["thread_id"]),
    }
    for key in ("resolvedBy", "resolvedAt"):
        if key in data:
            view[key] = data[key]
    delivery = []
    if not to:
        for handle, claim in claims.items():
            delivery.append({"handle": handle, "state": "claimed", "live": is_live(artifact, handle),
                             "session": claim.get("session"), "at": claim.get("at")})
    else:
        for handle in to:
            claim = claims.get(handle)
            if status == "resolved":
                state = "resolved"
            elif claim:
                state = "claimed"
            elif is_live(artifact, handle):
                state = "queued"
            else:
                state = "waiting"
            delivery.append({"handle": handle, "state": state, "live": is_live(artifact, handle),
                             "session": (claim or {}).get("session"), "at": (claim or {}).get("at")})
    view["delivery"] = delivery
    return view


def find_comment(artifact, comment_id):
    comment = message_store().message(comment_id)
    if (comment is None or comment["kind"] != "comment"
            or comment["context_kind"] != "artifact"
            or comment["context_id"] != artifact["slug"]):
        return None
    return comment


def find_artifact_for_comment(comment_id):
    comment = message_store().message(comment_id)
    if (comment is None or comment["kind"] != "comment"
            or comment["context_kind"] != "artifact"):
        return None, None
    artifact = load(comment["context_id"])
    if artifact is None:
        return None, None
    return artifact, comment


def reply(comment_id, body, author="agent"):
    if not isinstance(body, str):
        raise ValueError("body must be a string")
    body = body.strip()
    if not body:
        raise ValueError("body is required")
    if len(body) > MAX_COMMENT:
        raise ValueError(f"reply is longer than {MAX_COMMENT} characters")
    author = norm_handle(author, default="@agent")
    with guard():
        artifact, comment = find_artifact_for_comment(comment_id)
        if comment is None:
            raise KeyError(comment_id)
        store = message_store()
        created = time.time()
        reply_id = "r" + secrets.token_hex(3)
        store.append("artifact", artifact["slug"], author, "reply", body,
                     thread_id=comment["thread_id"], data={"author": author},
                     created=created, id=reply_id)
        # New thread activity requeues it for its other addressed handles.
        # Keep the reply author's claim so their own reply is not echoed back.
        store.requeue(comment["id"], keep=author)
        save(artifact)
        return {"id": reply_id, "author": author, "body": body, "created": now_iso(created)}


def set_status(comment_id, status, author="owner"):
    if status not in ("open", "resolved"):
        raise ValueError("status must be open or resolved")
    with guard():
        artifact, comment = find_artifact_for_comment(comment_id)
        if comment is None:
            raise KeyError(comment_id)
        store = message_store()
        data = dict(comment.get("data") or {})
        data["status"] = status
        data["resolvedBy"] = norm_handle(author, default=OWNER) if status == "resolved" else None
        data["resolvedAt"] = now_iso() if status == "resolved" else None
        store.set_data(comment["id"], data)
        if status == "resolved":
            store.resolve(comment["id"])
        else:
            store.reopen(comment["id"])
        save(artifact)
        return with_delivery(artifact, store.message(comment["id"]))


def release(comment_id, handle):
    """Hand a claimed comment back so another agent can pick it up."""
    handle = norm_handle(handle)
    with guard():
        artifact, comment = find_artifact_for_comment(comment_id)
        if comment is None:
            raise KeyError(comment_id)
        store = message_store()
        claimed = any(row["recipient"] == handle and row["state"] == messages.CLAIMED
                      for row in store.deliveries(comment["id"]))
        store.release(comment["id"], handle)
        if claimed:
            save(artifact)
        return with_delivery(artifact, comment)


def list_comments(slug, since=None, open_only=False):
    artifact = load(slug)
    if artifact is None:
        raise KeyError(slug)
    comments = [item for item in message_store().list_context("artifact", slug)
                if item["kind"] == "comment"]
    if isinstance(since, int):
        comments = [item for item in comments if item["seq"] > since]
    if open_only:
        comments = [item for item in comments
                    if (item.get("data") or {}).get("status") != "resolved"]
    return [with_delivery(artifact, comment) for comment in comments]


def inbox_read(slug, handle=None, since=None, include_all=False):
    artifact = load(slug)
    if artifact is None:
        raise KeyError(slug)
    comments = [item for item in message_store().list_context("artifact", slug)
                if item["kind"] == "comment"]
    if isinstance(since, int):
        comments = [item for item in comments if item["seq"] > since]
    if not include_all:
        comments = [item for item in comments
                    if (item.get("data") or {}).get("status") != "resolved"]
        if handle:
            comments = [item for item in comments
                        if handle in ((item.get("data") or {}).get("to") or [])]
    return [with_delivery(artifact, comment) for comment in comments]


def _claim_for_inbox(store, message, handle, session_id, until, now, include_all):
    data = message.get("data") or {}
    to = list(data.get("to") or [])
    rows = {row["recipient"]: row for row in store.deliveries(message["id"])}
    live = any(row["state"] == messages.CLAIMED and (row["claimed_until"] or 0) > now
               for row in rows.values())
    mine = rows.get(handle)
    if to:
        if handle in to:
            if mine is not None:
                if mine["state"] in (messages.ACKED, messages.RESOLVED):
                    return False
                if mine["state"] == messages.CLAIMED and (mine["claimed_until"] or 0) > now:
                    return False
                return store.claim(message["id"], handle, session=session_id,
                                   until=until, now=now)
            return store.claim_into(message["id"], handle, session=session_id,
                                    until=until, now=now)
        if not include_all:
            return False
        if mine is not None:
            if mine["state"] in (messages.ACKED, messages.RESOLVED):
                return False
            if mine["state"] == messages.CLAIMED and (mine["claimed_until"] or 0) > now:
                return False
        if live:
            return False
        return store.claim_into(message["id"], handle, session=session_id, until=until,
                                now=now, require_no_live_claims=True)
    if live:
        return False
    return store.claim_unaddressed(message["id"], handle, session=session_id,
                                   until=until, now=now)


def inbox(slug, handle, session=None, wait=0, lease=None, include_all=False, since=None):
    """Claim and return comments addressed to ``handle``; long-poll while empty.

    Each claim is leased for ``lease`` seconds (30 by default). A claim whose
    lease passed is ignored, so the next read redelivers the comment instead of
    losing it. ``wait`` also renews the caller's presence, which is what makes
    an agent "active" for mention routing.
    """
    handle = norm_handle(handle)
    deadline = time.time() + max(0, min(int(wait or 0), MAX_WAIT))
    renewed = None
    while True:
        claimed = []
        with guard():
            artifact = load(slug)
            if artifact is None:
                raise KeyError(slug)
            now = time.time()
            if renewed is None or now - renewed > 2:
                heartbeat(artifact, handle, session=session, lease=lease)
                # Polling renews presence, not the artifact's content time.
                save(artifact, touch=False)
                renewed = now
            session_id = (attach_find(artifact, handle, session) or {}).get("id")
            until = now + lease_seconds(lease)
            store = message_store()
            for message in store.list_context("artifact", slug):
                if message["kind"] != "comment":
                    continue
                if (message.get("data") or {}).get("status") == "resolved":
                    continue
                if isinstance(since, int) and message["seq"] <= since:
                    continue
                if not _claim_for_inbox(store, message, handle, session_id, until, now,
                                        include_all):
                    continue
                claimed.append(with_delivery(artifact, store.message(message["id"])))
            if claimed:
                save(artifact)
                return {"slug": slug, "handle": handle, "comments": claimed,
                        "session": session_id, "presence": artifact["presence"].get(handle)}
        if time.time() >= deadline:
            # The heartbeat above just went out, so report the live presence
            # instead of claiming the waiter is absent.
            return {"slug": slug, "handle": handle, "comments": [],
                    "session": (attach_find(artifact, handle, session) or {}).get("id"),
                    "presence": artifact["presence"].get(handle)}
        time.sleep(0.25)


def delete_artifact(slug):
    with guard():
        artifact = load(slug)
        if artifact is None:
            raise KeyError(slug)
        message_store().delete_context("artifact", slug)
        root = state_dir() / slug
        for child in sorted(root.rglob("*"), reverse=True):
            if child.is_file():
                child.unlink()
        for child in sorted(root.rglob("*"), reverse=True):
            if child.is_dir():
                child.rmdir()
        root.rmdir()
        return True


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
    artifact = ensure_migrated(artifact)
    origin = artifact.get("origin")
    handles = artifact_handles(artifact)
    comments = [item for item in message_store().list_context("artifact", artifact["slug"])
                if item["kind"] == "comment"]
    slug = artifact["slug"]
    return {
        "slug": slug,
        "title": artifact["title"],
        "created": artifact["created"],
        "updated": artifact["updated"],
        "currentVersion": current_version(artifact),
        "versions": artifact["versions"],
        "openComments": sum(1 for item in comments
                            if (item.get("data") or {}).get("status") != "resolved"),
        "totalComments": len(comments),
        "url": f"{public_base()}/a/{slug}",
        "rawBase": f"{content_base()}/a/{slug}",
        "origin": origin,
        "handles": handles,
        "sessions": session_view(artifact),
    }


def escape(value) -> str:
    return (str(value or "").replace("&", "&amp;").replace("<", "&lt;")
            .replace(">", "&gt;").replace('"', "&quot;"))


def review_page(template: str, artifact) -> str:
    """Embed the artifact's title and slug in the review page.

    The slug also travels on ``<body data-slug>``; the script reads it back from
    the URL, so the page still works when the template is opened directly.
    """
    # Frame first, title last: a title that literally contains another marker
    # must not have that marker expanded by a later pass.
    return (template.replace("__FRAME__", f"{content_base()}/a/{artifact['slug']}?review=1")
                    .replace("__SLUG__", escape(artifact["slug"]))
                    .replace("__TITLE__", escape(artifact["title"])))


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
