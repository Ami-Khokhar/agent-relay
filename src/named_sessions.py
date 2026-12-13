"""Persistent names for otherwise client-owned Relay session IDs."""
import json
import os
import re
import tempfile
import threading
import uuid
from datetime import datetime, timezone
from pathlib import Path


_ID = re.compile(r"^[A-Za-z0-9_-]{1,128}$")


def valid_id(value):
    return isinstance(value, str) and bool(_ID.fullmatch(value))


class NamedSessions:
    def __init__(self, path):
        self.path = Path(path)
        self.lock = threading.RLock()
        self.records = {}
        try:
            with self.path.open(encoding="utf-8") as stream:
                data = json.load(stream)
            if isinstance(data, dict):
                self.records = {key: value for key, value in data.items()
                                if valid_id(key) and isinstance(value, dict)
                                and isinstance(value.get("name"), str)
                                and isinstance(value.get("createdAt"), str)
                                and self._valid_timestamp(value.get("createdAt"))
                                and self._valid_timestamp(value.get("lastActivityAt",
                                                                     value.get("createdAt")))}
        except (FileNotFoundError, OSError, UnicodeDecodeError, json.JSONDecodeError):
            pass

    @staticmethod
    def _now():
        return datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")

    @staticmethod
    def _valid_timestamp(value):
        if not isinstance(value, str):
            return False
        try:
            datetime.fromisoformat(value.replace("Z", "+00:00"))
            return True
        except ValueError:
            return False

    @staticmethod
    def valid_name(name):
        return isinstance(name, str) and bool(name.strip()) and len(name.strip()) <= 100

    def _save(self):
        self.path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        fd, temp = tempfile.mkstemp(prefix=".sessions-", dir=str(self.path.parent))
        try:
            os.fchmod(fd, 0o600)
            with os.fdopen(fd, "w", encoding="utf-8") as stream:
                json.dump(self.records, stream, ensure_ascii=False)
                stream.flush()
                os.fsync(stream.fileno())
            os.replace(temp, self.path)
        finally:
            if os.path.exists(temp):
                os.unlink(temp)

    def count(self):
        with self.lock:
            return len(self.records)

    def name(self, session_id):
        with self.lock:
            record = self.records.get(session_id)
            return record["name"] if record else None

    def render(self, session_id, tasks):
        with self.lock:
            record = self.records[session_id]
            related = [task for task in tasks if task.get("sessionId") == session_id]
            active = sum(task.get("status") in ("queued", "running") for task in related)
            activity = [task.get("finishedAt") or task.get("createdAt") for task in related]
            latest = max([record.get("lastActivityAt", record["createdAt"])] +
                         [stamp for stamp in activity if stamp])
            return {"sessionId": session_id, "name": record["name"], "activeTasks": active,
                    "createdAt": record["createdAt"],
                    "lastActivityAt": latest}

    def create(self, name, tasks):
        if not self.valid_name(name):
            return 400, {"error": "invalid_name", "message": "name must contain 1 to 100 characters"}
        with self.lock:
            session_id = str(uuid.uuid4())
            stamp = self._now()
            self.records[session_id] = {"name": name.strip(), "createdAt": stamp, "lastActivityAt": stamp}
            try:
                self._save()
            except OSError:
                del self.records[session_id]
                raise
            return 201, self.render(session_id, tasks)

    def rename(self, session_id, name, tasks):
        if not valid_id(session_id):
            return 400, {"error": "invalid_session_id"}
        if not self.valid_name(name):
            return 400, {"error": "invalid_name", "message": "name must contain 1 to 100 characters"}
        with self.lock:
            if session_id not in self.records:
                return 404, {"error": "unknown_session"}
            previous = self.records[session_id].copy()
            self.records[session_id]["name"] = name.strip()
            self.records[session_id]["lastActivityAt"] = self._now()
            try:
                self._save()
            except OSError:
                self.records[session_id] = previous
                raise
            return 200, self.render(session_id, tasks)

    def list(self, name, tasks):
        with self.lock:
            ids = [key for key, value in self.records.items()
                   if name is None or value["name"].casefold() == name.casefold()]
            return {"sessions": [self.render(key, tasks) for key in ids]}
