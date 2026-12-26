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


def load(slug: str):
    if not SLUG_RE.fullmatch(slug or ""):
        return None
    path = artifact_path(slug)
    if path.parent.is_symlink() or path.is_symlink():
        return None
    artifact = read_json(path)
    if not isinstance(artifact, dict) or artifact.get("slug") != slug:
        return None
    if not isinstance(artifact.get("versions"), list) or not artifact["versions"]:
        return None
    return normalize(artifact)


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
        if not SLUG_RE.fullmatch(child.name) or child.is_symlink() or not child.is_dir() or (child / "artifact.json").is_symlink():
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
        comment = {
            "id": "c" + secrets.token_hex(8),
            "seq": artifact.get("nextSeq", 1),
            "version": number,
            "author": norm_handle(author, default=OWNER),
            "body": body,
            "anchor": clean_anchor,
            "status": "open",
            "created": now_iso(),
            "to": targets,
            "claims": {},
            "replies": [],
        }
        artifact["nextSeq"] = comment["seq"] + 1
        artifact["comments"].append(comment)
        save(artifact)
        return with_delivery(artifact, comment)


def claim_live(claim, moment=None) -> bool:
    """Whether a claim's lease still holds; an expired claim can be redelivered."""
    if not claim:
        return False
    return claim.get("until", 0) > (time.time() if moment is None else moment)


def with_delivery(artifact, comment):
    """Attach where a comment stands for each addressed agent."""
    view = dict(comment)
    view.pop("deliveryClaims", None)
    view.pop("deliveryAcks", None)
    now = time.time()
    claims = {handle: claim for handle, claim in (comment.get("claims") or {}).items()
              if claim_live(claim, now)}
    view["claims"] = claims
    delivery = []
    if not (comment.get("to") or []):
        for handle, claim in claims.items():
            delivery.append({"handle": handle, "state": "claimed", "live": is_live(artifact, handle),
                             "session": claim.get("session"), "at": claim.get("at")})
        view["delivery"] = delivery
        return view
    for handle in comment.get("to") or []:
        claim = claims.get(handle) or ((comment.get("deliveryClaims") or {}).get(handle) if claim_live((comment.get("deliveryClaims") or {}).get(handle)) else None)
        if comment.get("status") == "resolved" or handle in (comment.get("deliveryAcks") or {}):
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
    for comment in artifact["comments"]:
        if comment.get("id") == comment_id:
            return comment
    return None


def find_artifact_for_comment(comment_id):
    for artifact in all_artifacts():
        comment = find_comment(artifact, comment_id)
        if comment is not None:
            return artifact, comment
    return None, None


def reply(comment_id, body, author="agent"):
    if not isinstance(body, str):
        raise ValueError("body must be a string")
    body = body.strip()
    if not body:
        raise ValueError("body is required")
    if len(body) > MAX_COMMENT:
        raise ValueError(f"reply is longer than {MAX_COMMENT} characters")
    with guard():
        artifact, comment = find_artifact_for_comment(comment_id)
        if comment is None:
            raise KeyError(comment_id)
        item = {"id": "r" + secrets.token_hex(3), "author": norm_handle(author, default="@agent"),
                "body": body, "created": now_iso()}
        comment.setdefault("replies", []).append(item)
        # New thread activity requeues it for its other addressed handles.
        # Keep the reply author's claim so their own reply is not echoed back.
        comment["claims"] = {handle: claim for handle, claim in (comment.get("claims") or {}).items()
                             if handle == item["author"]}
        comment["deliveryClaims"] = {}
        comment["deliveryAcks"] = {}
        if item["author"] in (comment.get("to") or []):
            comment["deliveryAcks"][item["author"]] = {"eventId": item["id"]}
        save(artifact)
        return item


def set_status(comment_id, status, author="owner"):
    if status not in ("open", "resolved"):
        raise ValueError("status must be open or resolved")
    with guard():
        artifact, comment = find_artifact_for_comment(comment_id)
        if comment is None:
            raise KeyError(comment_id)
        reopening = status == "open" and comment.get("status") == "resolved"
        comment["status"] = status
        comment["resolvedBy"] = norm_handle(author, default=OWNER) if status == "resolved" else None
        comment["resolvedAt"] = now_iso() if status == "resolved" else None
        if reopening:
            comment["claims"] = {}
            comment["deliveryClaims"] = {}
            comment["deliveryAcks"] = {}
        save(artifact)
        return with_delivery(artifact, comment)


def release(comment_id, handle):
    """Hand a claimed comment back so another agent can pick it up."""
    handle = norm_handle(handle)
    with guard():
        artifact, comment = find_artifact_for_comment(comment_id)
        if comment is None:
            raise KeyError(comment_id)
        claims = comment.get("claims") or {}
        if claims.pop(handle, None) is None:
            # The lease may already have expired and been pruned: releasing
            # twice is a no-op, not a 404 for a comment that still exists.
            return with_delivery(artifact, comment)
        save(artifact)
        return with_delivery(artifact, comment)


def list_comments(slug, since=None, open_only=False):
    artifact = load(slug)
    if artifact is None:
        raise KeyError(slug)
    comments = artifact["comments"]
    if isinstance(since, int):
        comments = [item for item in comments if item.get("seq", 0) > since]
    if open_only:
        comments = [item for item in comments if item.get("status") != "resolved"]
    return [with_delivery(artifact, comment) for comment in comments]


def inbox(slug, handle, session=None, wait=0, lease=None, include_all=False, since=None):
    """Claim and return comments addressed to ``handle``; long-poll while empty.

    Each claim is leased for ``lease`` seconds (30 by default). A claim whose
    lease passed is ignored and pruned, so the next read redelivers the comment
    instead of losing it. ``wait`` also renews the caller's presence, which is
    what makes an agent "active" for mention routing.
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
            seconds = lease_seconds(lease)
            for comment in artifact["comments"]:
                if comment.get("status") == "resolved":
                    continue
                if isinstance(since, int) and comment.get("seq", 0) <= since:
                    continue
                claims = comment.setdefault("claims", {})
                for other, claim in list(claims.items()):
                    if not claim_live(claim, now):
                        claims.pop(other)
                targets = comment.get("to") or []
                addressed = handle in targets
                # An unaddressed comment belongs to whoever is attached, so the
                # first agent to read its inbox claims it.
                broadcast = not targets and not claims
                # Never widen onto a live claim: that would deliver the same
                # work to two agents.
                unified_live = any(claim_live(c, now) for c in (comment.get("deliveryClaims") or {}).values())
                others = include_all and bool(targets) and not addressed and not claims and not unified_live
                if not (addressed or broadcast or others):
                    continue
                if handle in claims or handle in (comment.get("deliveryAcks") or {}):
                    continue
                if claim_live((comment.get("deliveryClaims") or {}).get(handle), now):
                    continue
                claims[handle] = {"session": session_id, "at": now_iso(now),
                                  "until": now + seconds}
                claimed.append(with_delivery(artifact, comment))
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
    origin = artifact.get("origin")
    handles = artifact_handles(artifact)
    comments = artifact.get("comments") or []
    slug = artifact["slug"]
    return {
        "slug": slug,
        "title": artifact["title"],
        "created": artifact["created"],
        "updated": artifact["updated"],
        "currentVersion": current_version(artifact),
        "versions": artifact["versions"],
        "openComments": sum(1 for item in comments if item.get("status") != "resolved"),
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


def _delivery_event(comment):
    return (comment.get("replies") or [comment])[-1]


def delivery_items(recipient):
    recipient = norm_handle(recipient)
    items = []
    with guard():
        for artifact in all_artifacts():
            for comment in artifact["comments"]:
                if comment.get("status") == "resolved" or recipient not in (comment.get("to") or []):
                    continue
                event = _delivery_event(comment)
                ack = (comment.get("deliveryAcks") or {}).get(recipient) or {}
                if ack.get("eventId") == event.get("id") or (ack and event.get("author") == recipient):
                    continue
                claim = (comment.get("deliveryClaims") or {}).get(recipient) or {}
                native = (comment.get("claims") or {}).get(recipient)
                active = (claim.get("eventId") == event.get("id") and claim_live(claim)) or claim_live(native)
                try:
                    created = datetime.fromisoformat(event["created"].replace("Z", "+00:00")).timestamp()
                except (KeyError, ValueError, TypeError):
                    created = 0.0
                items.append({"surface": "artifact", "id": event.get("id"), "threadId": comment.get("id"),
                    "replyTo": comment.get("id") if event is not comment else None, "author": event.get("author"),
                    "body": event.get("body"), "created": created, "recipients": comment.get("to") or [],
                    "kind": "reply" if event is not comment else "comment",
                    "context": {"slug": artifact["slug"], "version": comment.get("version"), "anchor": comment.get("anchor")},
                    "status": "open", "state": "claimed" if active else "pending",
                    "replies": comment.get("replies") or [], "commentId": comment.get("id")})
    return items


def claim_delivery(slug, event_id, recipient, lease=None):
    recipient = norm_handle(recipient)
    with guard():
        artifact = load(slug)
        if not artifact:
            return None
        for comment in artifact["comments"]:
            if comment.get("status") == "resolved" or recipient not in (comment.get("to") or []) or _delivery_event(comment).get("id") != event_id:
                continue
            if recipient in (comment.get("deliveryAcks") or {}) or claim_live((comment.get("claims") or {}).get(recipient)) or claim_live((comment.get("deliveryClaims") or {}).get(recipient)):
                return None
            receipt = secrets.token_hex(32)
            comment.setdefault("deliveryClaims", {})[recipient] = {"eventId": event_id, "receiptHash": hashlib.sha256(receipt.encode()).hexdigest(), "until": time.time() + lease_seconds(lease)}
            save(artifact)
            return receipt
    return None


def finish_delivery(slug, event_id, recipient, receipt, action):
    recipient = norm_handle(recipient)
    if action not in ("ack", "release") or not isinstance(receipt, str):
        return False
    digest = hashlib.sha256(receipt.encode()).hexdigest()
    with guard():
        artifact = load(slug)
        if not artifact:
            return False
        for comment in artifact["comments"]:
            if _delivery_event(comment).get("id") != event_id or recipient not in (comment.get("to") or []):
                continue
            ack = (comment.get("deliveryAcks") or {}).get(recipient) or {}
            if action == "ack" and ack.get("eventId") == event_id and secrets.compare_digest(ack.get("receiptHash", ""), digest):
                return True
            claims = comment.get("deliveryClaims") or {}
            claim = claims.get(recipient) or {}
            if claim.get("eventId") != event_id or not claim_live(claim) or not secrets.compare_digest(claim.get("receiptHash", ""), digest):
                return False
            claims.pop(recipient)
            if action == "ack":
                comment.setdefault("deliveryAcks", {})[recipient] = {"eventId": event_id, "receiptHash": digest}
            save(artifact)
            return True
    return False
