"""Per-client credentials for remote MCP access.

One key per cloud client, kept as a SHA-256 and never in clear text, carrying the agents it may
address, the tools it may call, and its own ceilings. A file that cannot be read or validated
refuses every key rather than granting the owner's authority, so a broken file closes the door
instead of opening it.
"""
from __future__ import annotations

import hashlib
import hmac
import json
import os
import re
from pathlib import Path

TOOLS = ("list_agents", "delegate", "get_task", "wait_task", "cancel_task")
FIELDS = {"id", "tokenSha256", "agents", "tools", "maxConcurrent", "maxTasksPerHour"}
_ID_RE = re.compile(r"[A-Za-z0-9_.~-]{1,64}")
_SHA_RE = re.compile(r"[0-9a-f]{64}")


class PrincipalError(ValueError):
    """The principals file is unreadable, malformed, or names something it may not."""


def config_path():
    """Where the principals file lives; ``AGENT_RELAY_PRINCIPALS_FILE`` overrides it."""
    explicit = (os.environ.get("AGENT_RELAY_PRINCIPALS_FILE")
                or os.environ.get("A2A_RELAY_PRINCIPALS_FILE") or "").strip()
    return Path(explicit) if explicit else Path.home() / ".config" / "agent-relay" / "principals.json"


def token_hash(token):
    return hashlib.sha256(token.encode("utf-8")).hexdigest()


def _names(entry, field, where, allowed=None):
    value = entry.get(field)
    if not isinstance(value, list) or not value:
        raise PrincipalError(f"{where}: {field} must be a non-empty array")
    names = []
    for name in value:
        if not isinstance(name, str) or not name.strip():
            raise PrincipalError(f"{where}: {field} entries must be non-blank strings")
        name = name.strip()
        if allowed is not None and name not in allowed:
            raise PrincipalError(f"{where}: {field} names {name!r}, which is not a remote tool")
        if name not in names:
            names.append(name)
    return names


def _count(entry, field, where, default, allow_zero):
    value = entry.get(field, default)
    if not isinstance(value, int) or isinstance(value, bool):
        raise PrincipalError(f"{where}: {field} must be a whole number")
    if value < 0 or (value == 0 and not allow_zero):
        raise PrincipalError(f"{where}: {field} must be positive")
    return value


def load(path=None):
    """Read the file into ``{tokenSha256: principal}``. A missing file means no remote keys."""
    path = Path(path) if path is not None else config_path()
    try:
        raw = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return {}
    except OSError as exc:
        raise PrincipalError(f"cannot read {path}: {exc}") from exc
    try:
        document = json.loads(raw)
    except ValueError as exc:
        raise PrincipalError(f"{path} is not valid JSON: {exc}") from exc
    if not isinstance(document, dict) or not isinstance(document.get("principals"), list):
        raise PrincipalError(f"{path} must be an object with a principals array")
    principals = {}
    seen_ids = set()
    for index, entry in enumerate(document["principals"]):
        where = f"{path}: principals[{index}]"
        if not isinstance(entry, dict):
            raise PrincipalError(f"{where} must be an object")
        unknown = set(entry) - FIELDS
        if unknown:
            raise PrincipalError(f"{where} has an unknown field {sorted(unknown)[0]!r}")
        identifier = entry.get("id")
        if not isinstance(identifier, str) or not _ID_RE.fullmatch(identifier.strip()):
            raise PrincipalError(f"{where}: id must match [A-Za-z0-9_.~-] and be at most 64 characters")
        identifier = identifier.strip()
        if identifier in seen_ids:
            raise PrincipalError(f"{where}: id {identifier!r} appears twice")
        seen_ids.add(identifier)
        digest = entry.get("tokenSha256")
        if not isinstance(digest, str) or not _SHA_RE.fullmatch(digest):
            raise PrincipalError(f"{where}: tokenSha256 must be 64 lowercase hex characters")
        if digest in principals:
            raise PrincipalError(f"{where}: two principals share one token hash")
        principals[digest] = {
            "id": identifier,
            "agents": _names(entry, "agents", where),
            "tools": _names(entry, "tools", where, allowed=TOOLS),
            "maxConcurrent": _count(entry, "maxConcurrent", where, 1, allow_zero=False),
            "maxTasksPerHour": _count(entry, "maxTasksPerHour", where, 0, allow_zero=True),
        }
    return principals


def resolve(principals, authorization):
    """The principal a request's bearer key names, or ``None``. Never compares the key itself."""
    scheme, _, supplied = (authorization or "").partition(" ")
    if scheme.lower() != "bearer":
        return None
    supplied = supplied.strip()
    if not supplied:
        return None
    digest = token_hash(supplied)
    match = None
    for known, principal in principals.items():
        # Compare every stored digest so a hit costs the same time as a miss.
        if hmac.compare_digest(known.encode("utf-8"), digest.encode("utf-8")):
            match = principal
    return match


def allows_agent(principal, agent_id):
    return agent_id in principal["agents"]


def allows_tool(principal, name):
    return name in principal["tools"]
