"""Registry pin helpers for owner submitted native doorway jobs."""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import stat


def executable_identity(agent):
    """Return stable executable identity for a command/stdio registry entry."""
    if agent.get("type") not in ("command", "stdio"):
        raise ValueError("doorway supports command and stdio agents only")
    command = agent.get("command")
    if not isinstance(command, str) or not command:
        raise ValueError("agent command is missing")
    path = shutil.which(command) if not os.path.isabs(command) else command
    if not path:
        raise ValueError("agent executable cannot be resolved")
    path = os.path.realpath(path)
    info = os.stat(path)
    if not stat.S_ISREG(info.st_mode) or not os.access(path, os.X_OK):
        raise ValueError("agent executable is not an executable file")
    digest = hashlib.sha256()
    with open(path, "rb") as binary:
        for chunk in iter(lambda: binary.read(1024 * 1024), b""):
            digest.update(chunk)
    return {"sha256": digest.hexdigest(), "path": path, "device": info.st_dev, "inode": info.st_ino,
            "size": info.st_size, "mtimeNs": info.st_mtime_ns}


def registry_pin(agent, cwd, *, identity=None):
    """Hash the resolved worker contract, including role, executable and canonical cwd."""
    if not isinstance(cwd, str) or not os.path.isabs(cwd) or not os.path.isdir(cwd):
        raise ValueError("cwd must be an existing absolute directory")
    if os.path.realpath(cwd) == "/":
        raise ValueError("root is not a doorway workspace")
    resolved = {key: value for key, value in agent.items() if key != "command"}
    resolved["command"] = identity or executable_identity(agent)
    resolved["cwd"] = os.path.realpath(cwd)
    document = {"registry": resolved}
    encoded = json.dumps(document, sort_keys=True, separators=(",", ":"),
                         ensure_ascii=True).encode("ascii")
    return hashlib.sha256(encoded).hexdigest()


def valid_pin(value):
    return isinstance(value, str) and len(value) == 64 and all(c in "0123456789abcdef" for c in value)
