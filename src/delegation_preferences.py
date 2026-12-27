"""Owner-controlled local delegation preferences.

Reads are side-effect free. Writes are serialized across processes and replace the
private JSON file atomically; proposals never change policy until approved.
"""
import contextlib
import copy
try:
    import fcntl
except ImportError:  # Windows
    fcntl = None
    import msvcrt
import json
import os
from pathlib import Path
import tempfile
import threading
import time
import uuid

_PRESETS = {
    "conservative": dict(mode="explicit", concurrency=1, maxTasks=2, maxDepth=0,
                         timeoutMs=300000, retries=0, reviewers=0),
    "medium": dict(mode="balanced", concurrency=3, maxTasks=6, maxDepth=1,
                   timeoutMs=900000, retries=1, reviewers=1),
    "aggressive": dict(mode="proactive", concurrency=6, maxTasks=15, maxDepth=2,
                       timeoutMs=1800000, retries=2, reviewers=2),
}
_LIMITS = {"concurrency": (1, 100), "maxTasks": (1, 1000), "maxDepth": (0, 20),
           "timeoutMs": (1, 86400000), "retries": (0, 100), "reviewers": (0, 100),
           "checkpointIntervalSeconds": (10, 86400)}
_TTL = 86400
_LOCK = threading.RLock()
_NOTIFICATION_MODES = {"automatic", "silent", "completion", "failure", "attention", "all"}


def _path():
    return Path(os.environ.get("AGENT_RELAY_PREFERENCES_FILE") or
                Path.home() / ".config" / "agent-relay" / "delegation.json").expanduser()


def _empty():
    return {"version": 1, "revision": 0, "policies": {}, "history": [], "proposals": []}


def _native_path(path=None):
    # Sibling store for native-only fields (notificationMode). Prior Python
    # runtimes ignore this file and reject unknown fields in the shared one,
    # so native runtimes must never persist notificationMode in the shared file.
    path = path or _path()
    if path.suffix == ".json":
        return path.with_name(path.stem + ".native.json")
    return path.with_name(path.name + ".native.json")


def _empty_native():
    return {"version": 1, "policies": {}, "proposals": []}


def _validate_native(data):
    if (not isinstance(data, dict) or set(data) != {"version", "policies", "proposals"}
            or data.get("version") != 1 or not isinstance(data.get("policies"), dict)
            or not isinstance(data.get("proposals"), list)):
        raise ValueError("invalid delegation preferences file")
    for scope, entry in data["policies"].items():
        if scope != "global":
            kind, separator, value = scope.partition(":")
            if not separator or kind not in ("workspace", "session", "task"):
                raise ValueError("invalid delegation preferences file")
            _scope(**{kind if kind == "workspace" else kind + "_id": value})
        if (not isinstance(entry, dict) or set(entry.get("changes", {})) != {"notificationMode"}
                or (entry.get("expiresAt") is not None
                    and type(entry["expiresAt"]) not in (int, float))):
            raise ValueError("invalid delegation preferences file")
        _validate(entry["changes"], allow_native=True)
    for item in data["proposals"]:
        if (not isinstance(item, dict) or not isinstance(item.get("id"), str)
                or item.get("status") not in ("pending", "approved", "dismissed")
                or not isinstance(item.get("scope"), str) or not isinstance(item.get("revision"), int)
                or not isinstance(item.get("reason"), str)
                or "notificationMode" not in item.get("changes", {})):
            raise ValueError("invalid delegation preferences file")
        scope = item["scope"]
        if scope != "global":
            kind, separator, value = scope.partition(":")
            if not separator or kind not in ("workspace", "session", "task"):
                raise ValueError("invalid delegation preferences file")
            _scope(**{kind if kind == "workspace" else kind + "_id": value})
        _validate(item.get("changes"), allow_native=True)
    return data


def _read_native(path=None):
    path = _native_path(path)
    try:
        with path.open(encoding="utf-8") as stream:
            data = json.load(stream)
    except FileNotFoundError:
        return _empty_native()
    except (json.JSONDecodeError, UnicodeError) as exc:
        raise ValueError("invalid delegation preferences file") from exc
    return _validate_native(data)


def _read(path):
    try:
        with path.open(encoding="utf-8") as stream:
            data = json.load(stream)
    except FileNotFoundError:
        return _empty()
    except (json.JSONDecodeError, UnicodeError) as exc:
        raise ValueError("invalid delegation preferences file") from exc
    if (not isinstance(data, dict) or data.get("version") != 1
            or not isinstance(data.get("revision"), int)
            or not isinstance(data.get("policies"), dict)
            or not isinstance(data.get("history"), list)
            or not isinstance(data.get("proposals"), list)):
        raise ValueError("invalid delegation preferences file")
    for scope, entry in data["policies"].items():
        if (not isinstance(scope, str) or not isinstance(entry, dict)
                or not isinstance(entry.get("changes"), dict)
                or (entry.get("expiresAt") is not None and type(entry["expiresAt"]) not in (int, float))):
            raise ValueError("invalid delegation preferences file")
        _validate(entry["changes"], allow_native=True)
    for item in data["proposals"]:
        if (not isinstance(item, dict) or not isinstance(item.get("id"), str)
                or item.get("status") not in ("pending", "approved", "dismissed")
                or not isinstance(item.get("scope"), str) or not isinstance(item.get("revision"), int)
                or not isinstance(item.get("reason"), str)):
            raise ValueError("invalid delegation preferences file")
        scope = item["scope"]
        if scope != "global":
            kind, separator, value = scope.partition(":")
            if not separator or kind not in ("workspace", "session", "task"):
                raise ValueError("invalid delegation preferences file")
            _scope(**{kind if kind == "workspace" else kind + "_id": value})
        _validate(item.get("changes"), allow_native=True)
    _read_native(path)
    return data


def _atomic_write(path, data):
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=path.parent,
                                         prefix=".delegation-", delete=False) as stream:
            temporary = stream.name
            try:
                os.chmod(temporary, 0o600)
            except OSError:
                pass
            json.dump(data, stream, sort_keys=True)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
        temporary = None
    finally:
        if temporary is not None:
            os.unlink(temporary)


def _split_native(data):
    # Move native-only fields out of the shared document before it is
    # written, so prior Python runtimes can still read it. Existing native
    # policies/proposals are preserved; fields extracted from a legacy
    # shared file win. A scope listed by reset_policy is dropped entirely.
    shared = copy.deepcopy(data)
    native = _read_native()
    for scope in shared.pop("_native_remove_scopes", []):
        native["policies"].pop(scope, None)
    for scope, entry in list(shared["policies"].items()):
        changes = entry.get("changes", {})
        if "notificationMode" in changes:
            native["policies"][scope] = {
                "changes": {"notificationMode": changes.pop("notificationMode")},
                "expiresAt": entry.get("expiresAt")}
            if not changes:
                del shared["policies"][scope]
    kept, moved = [], []
    native_ids = {item["id"] for item in native["proposals"]}
    for proposal in shared["proposals"]:
        if "notificationMode" in proposal.get("changes", {}):
            if proposal["id"] not in native_ids:
                moved.append(proposal)
        else:
            kept.append(proposal)
    shared["proposals"] = kept
    native["proposals"] = native["proposals"] + moved
    return shared, native


@contextlib.contextmanager
def _write():
    path = _path()
    with _LOCK:
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        fd = os.open(str(path) + ".lock", os.O_CREAT | os.O_RDWR, 0o600)
        try:
            if fcntl is not None:
                fcntl.flock(fd, fcntl.LOCK_EX)
            else:
                if os.fstat(fd).st_size == 0:
                    os.write(fd, b"0")
                os.lseek(fd, 0, os.SEEK_SET)
                msvcrt.locking(fd, msvcrt.LK_LOCK, 1)
            data = _read(path)
            data["policies"] = {key: entry for key, entry in data["policies"].items() if _active(entry)}
            yield data
            shared, native = _split_native(data)
            existing_native = _read_native(path)
            if native != existing_native:
                _atomic_write(_native_path(path), native)
            _atomic_write(path, shared)
        finally:
            if fcntl is not None:
                fcntl.flock(fd, fcntl.LOCK_UN)
            else:
                os.lseek(fd, 0, os.SEEK_SET)
                msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)
            os.close(fd)


def _scope(workspace=None, session_id=None, task_id=None):
    values = [("workspace", workspace), ("session", session_id), ("task", task_id)]
    selected = [(kind, value) for kind, value in values if value is not None]
    if len(selected) > 1:
        raise ValueError("choose only one scope")
    if not selected:
        return "global"
    kind, value = selected[0]
    if not isinstance(value, (str, os.PathLike)) or not str(value).strip() or len(str(value)) > 4096:
        raise ValueError("scope must be a nonempty string")
    if kind == "workspace":
        try:
            path = Path(value).expanduser()
            if not path.is_absolute():
                raise ValueError("workspace must be an absolute path")
            value = str(path.resolve())
        except (OSError, RuntimeError) as exc:
            raise ValueError("invalid workspace path") from exc
    elif not isinstance(value, str) or len(value) > 128:
        raise ValueError("scope must be a nonempty string of at most 128 characters")
    return kind + ":" + value


def _validate(changes, allow_native=False):
    if not isinstance(changes, dict) or not changes:
        raise ValueError("changes must be a nonempty object")
    allowed = set(_LIMITS) | {"profile", "mode", "routing", "guidance"}
    if allow_native:
        # Tolerating a stored native-only field while reading existing files
        # is not accepting it as new Python input (see set_policy/propose).
        allowed.add("notificationMode")
    if set(changes) - allowed:
        raise ValueError("unknown preference: " + ", ".join(sorted(map(str, set(changes) - allowed))))
    result = copy.deepcopy(changes)
    if "profile" in result and (not isinstance(result["profile"], str) or result["profile"] not in _PRESETS):
        raise ValueError("invalid profile")
    if "mode" in result and (not isinstance(result["mode"], str) or result["mode"] not in ("explicit", "balanced", "proactive")):
        raise ValueError("invalid mode")
    for key, (low, high) in _LIMITS.items():
        if key in result and (type(result[key]) is not int or not low <= result[key] <= high):
            raise ValueError("invalid " + key)
    if "notificationMode" in result and (not isinstance(result["notificationMode"], str)
                                         or result["notificationMode"] not in _NOTIFICATION_MODES):
        raise ValueError("invalid notificationMode")
    if "guidance" in result and (not isinstance(result["guidance"], str) or len(result["guidance"]) > 10000):
        raise ValueError("invalid guidance")
    if "routing" in result:
        routes = result["routing"]
        if not isinstance(routes, dict) or set(routes) - {"light", "scoped", "review"}:
            raise ValueError("invalid routing")
        if any(value is not None and (not isinstance(value, str) or not value.strip() or len(value) > 256)
               for value in routes.values()):
            raise ValueError("invalid routing agent")
    return result


def _active(entry):
    return entry.get("expiresAt") is None or entry["expiresAt"] > time.time()


def _apply(target, changes):
    if "profile" in changes:
        target.update(_PRESETS[changes["profile"]])
    for key, value in changes.items():
        if key == "notificationMode":
            # Native-only: never expose or apply it through Python.
            continue
        if key == "routing":
            target.setdefault("routing", {}).update(value)
        else:
            target[key] = copy.deepcopy(value)


def _scopes(workspace=None, session_id=None, task_id=None):
    scopes = ["global"]
    if workspace is not None:
        path = Path(_scope(workspace=workspace).split(":", 1)[1])
        scopes.extend("workspace:" + str(parent) for parent in reversed((path, *path.parents)))
    if session_id is not None:
        scopes.append(_scope(session_id=session_id))
    if task_id is not None:
        scopes.append(_scope(task_id=task_id))
    return scopes


def effective(workspace=None, session_id=None, task_id=None):
    data = _read(_path())
    return _effective_scopes(data, _scopes(workspace, session_id, task_id))


def _effective(data, workspace=None, session_id=None, task_id=None):
    return _effective_scopes(data, _scopes(workspace, session_id, task_id))


def _effective_scopes(data, scopes):
    result = dict(profile="medium", routing={"light": None, "scoped": None, "review": None},
                  checkpointIntervalSeconds=900)
    result.update(_PRESETS["medium"])
    ceilings = {}
    for scope in scopes:
        entry = data["policies"].get(scope)
        if entry and _active(entry):
            _apply(result, entry["changes"])
            for key, ceiling in ceilings.items():
                result[key] = min(result[key], ceiling)
            for key in _LIMITS:
                if key in entry["changes"]:
                    ceilings[key] = result[key]
    seconds = result.get("checkpointIntervalSeconds", 900)
    result["checkpointIntervalSeconds"] = seconds
    result["checkpointIntervalMinutes"] = seconds // 60 if seconds % 60 == 0 else seconds / 60
    return result


def resolved(workspace=None, session_id=None, task_id=None):
    """Return the matching policy, or None when no owner policy applies."""
    data = _read(_path())
    scopes = _scopes(workspace, session_id, task_id)
    if not any(scope in data["policies"] and _active(data["policies"][scope]) for scope in scopes):
        return None
    return _effective_scopes(data, scopes)


def configured(workspace=None, session_id=None, task_id=None):
    return resolved(workspace, session_id, task_id) is not None


def _audit(data, action, scope, details=None):
    data["history"].append({"action": action, "scope": scope, "at": time.time(), "details": details})
    data["history"] = data["history"][-200:]


def _set(data, scope, changes):
    existing = data["policies"].get(scope, {})
    combined = copy.deepcopy(existing.get("changes", {})) if _active(existing) else {}
    # Store expanded profile values so a later partial update retains the preset.
    _apply(combined, changes)
    data["policies"][scope] = {"changes": combined,
                               "expiresAt": time.time() + _TTL if scope.startswith(("session:", "task:")) else None}
    data["revision"] += 1
    _audit(data, "set", scope, changes)


def set_policy(changes, workspace=None, session_id=None, task_id=None):
    scope = _scope(workspace, session_id, task_id)
    changes = _validate(changes)
    with _write() as data:
        _set(data, scope, changes)
    return effective(workspace, session_id, task_id)


def reset_policy(workspace=None, session_id=None, task_id=None):
    scope = _scope(workspace, session_id, task_id)
    with _write() as data:
        data["policies"].pop(scope, None)
        data.setdefault("_native_remove_scopes", []).append(scope)
        data["revision"] += 1
        _audit(data, "reset", scope)
    return effective(workspace, session_id, task_id)


def history():
    return copy.deepcopy(_read(_path())["history"])


def propose(changes, reason, workspace=None, session_id=None, task_id=None):
    scope = _scope(workspace, session_id, task_id)
    changes = _validate(changes)
    if not isinstance(reason, str) or not reason.strip() or len(reason) > 10000:
        raise ValueError("reason must be a nonempty string")
    with _write() as data:
        proposal = {"id": uuid.uuid4().hex, "status": "pending", "scope": scope,
                    "changes": changes, "reason": reason, "revision": data["revision"], "at": time.time()}
        data["proposals"].append(proposal)
        data["proposals"] = data["proposals"][-200:]
        _audit(data, "propose", scope, {"id": proposal["id"]})
    return copy.deepcopy(proposal)


def proposals():
    return copy.deepcopy(_read(_path())["proposals"])


def pending_proposals():
    data = _read(_path())
    pending = []
    for item in data["proposals"]:
        if item["status"] == "pending":
            proposal = copy.deepcopy(item)
            proposal["stale"] = item["revision"] != data["revision"]
            pending.append(proposal)
    return pending


def preview(proposal_id):
    data = _read(_path())
    proposal = next((item for item in data["proposals"] if item.get("id") == proposal_id), None)
    if proposal is None or proposal.get("status") != "pending":
        raise ValueError("proposal not found or already decided")
    if proposal.get("revision") != data["revision"]:
        raise ValueError("proposal is stale; create a new proposal")
    scope = proposal["scope"]
    context = {}
    if scope != "global":
        kind, value = scope.split(":", 1)
        context[kind if kind == "workspace" else kind + "_id"] = value
    before = _effective(data, **context)
    _set(data, scope, _validate(proposal["changes"]))
    return {"proposal": copy.deepcopy(proposal), "before": before,
            "after": _effective(data, **context)}


def _decide(proposal_id, approve_it):
    if not isinstance(proposal_id, str) or not proposal_id:
        raise ValueError("invalid proposal id")
    with _write() as data:
        proposal = next((item for item in data["proposals"] if item["id"] == proposal_id), None)
        if proposal is None or proposal["status"] != "pending":
            raise ValueError("proposal not found or already decided")
        if approve_it:
            if proposal["revision"] != data["revision"]:
                raise ValueError("proposal is stale; create a new proposal")
            _set(data, proposal["scope"], _validate(proposal["changes"]))
        proposal["status"] = "approved" if approve_it else "dismissed"
        _audit(data, proposal["status"], proposal["scope"], {"id": proposal_id})
        result = copy.deepcopy(proposal)
    return result


def approve(proposal_id):
    return _decide(proposal_id, True)


def dismiss(proposal_id):
    return _decide(proposal_id, False)
