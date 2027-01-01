"""Durable, metadata-only execution history.

The ledger stores one row per task. Provider content and errors never enter it.
"""
import base64
from datetime import datetime, timezone
import json
import os
import sqlite3
import threading


_FIELDS = ("id", "parentTaskId", "rootTaskId", "depth", "sessionId", "agentId",
           "workflowId", "stepId", "teamId", "assignmentId", "participantId",
           "status", "createdAt", "startedAt", "finishedAt", "runtimeMs",
           "inputChars", "outputChars", "inputTokens", "outputTokens")
_FILTERS = {"taskId": "id", "rootTaskId": "rootTaskId", "sessionId": "sessionId",
            "agentId": "agentId", "workflowId": "workflowId", "teamId": "teamId",
            "status": "status"}
_STATUSES = {"queued", "running", "completed", "failed", "timed_out", "cancelled", "interrupted"}
_TERMINAL = _STATUSES - {"queued", "running"}
# Cursors write a missing timestamp as an empty one, so the page order treats both as one value.
# The indexes use the same expression, so SQLite reads a page without sorting.
_CREATED = "COALESCE(createdAt, '')"


def _duration(start, end):
    if not start or not end:
        return None
    try:
        a = datetime.fromisoformat(start.replace("Z", "+00:00"))
        b = datetime.fromisoformat(end.replace("Z", "+00:00"))
        return max(0, int((b - a).total_seconds() * 1000))
    except (ValueError, TypeError):
        return None


def _count(value):
    return min(value, 2**63 - 1) if isinstance(value, int) and not isinstance(value, bool) and value >= 0 else None


def _filters(filters):
    if not isinstance(filters, dict) or set(filters) - (set(_FILTERS) | {"limit", "cursor"}):
        raise ValueError("invalid history filters")
    result = {}
    for key in _FILTERS:
        if key in filters:
            value = filters[key]
            if not isinstance(value, str) or not value or len(value) > 1024:
                raise ValueError("invalid " + key)
            if key == "status" and value not in _STATUSES:
                raise ValueError("invalid status")
            result[key] = value
    limit = filters.get("limit", "100")
    if not isinstance(limit, str) or not limit.isascii() or not limit.isdigit() or not 1 <= int(limit) <= 500:
        raise ValueError("invalid limit")
    cursor = filters.get("cursor")
    if cursor is not None:
        try:
            if not isinstance(cursor, str) or len(cursor) > 4096:
                raise ValueError()
            decoded = json.loads(base64.b64decode(cursor.encode(), altchars=b"-_", validate=True))
            if not isinstance(decoded, list) or len(decoded) != 2 or not all(isinstance(x, str) for x in decoded) or not decoded[1]:
                raise ValueError()
            cursor = decoded
        except (ValueError, TypeError, UnicodeError, json.JSONDecodeError) as exc:
            raise ValueError("invalid cursor") from exc
    return result, int(limit), cursor


class ExecutionHistory:
    def __init__(self, path):
        self.path = os.fspath(path)
        self._lock = threading.RLock()
        # Create privately before SQLite opens the file, independent of the process umask.
        if self.path != ":memory:":
            fd = os.open(self.path, os.O_CREAT | os.O_RDWR, 0o600)
            os.close(fd)
        self._db = sqlite3.connect(self.path, check_same_thread=False)
        self._db.row_factory = sqlite3.Row
        with self._db:
            self._db.execute("CREATE TABLE IF NOT EXISTS tasks (" + ", ".join(
                '"%s" %s' % (field, "INTEGER" if field in {"depth", "runtimeMs", "inputChars", "outputChars", "inputTokens", "outputTokens"} else "TEXT")
                + (" PRIMARY KEY" if field == "id" else "") for field in _FIELDS) + ")")
            self._db.execute("CREATE INDEX IF NOT EXISTS tasks_created_order ON tasks (" + _CREATED + " DESC, id DESC)")
            self._db.execute("DROP INDEX IF EXISTS tasks_created")
            for field in _FILTERS.values():
                if field != "id":
                    self._db.execute('CREATE INDEX IF NOT EXISTS "tasks_%s_created" ON tasks ("%s", %s DESC, id DESC)' % (field, field, _CREATED))
                    self._db.execute('DROP INDEX IF EXISTS "tasks_%s"' % field)

    def close(self):
        with self._lock:
            self._db.close()

    def record(self, task):
        if not isinstance(task, dict) or not isinstance(task.get("id"), str) or not task["id"] or task.get("status") not in _STATUSES:
            raise ValueError("invalid task")
        row = {key: task.get(key) for key in _FIELDS}
        row["rootTaskId"] = row["rootTaskId"] or task["id"]
        row["teamId"] = row["teamId"] or task.get("_team_id")
        row["participantId"] = row["participantId"] or task.get("_team_participant_id")
        for key in ("input", "output"):
            val = task.get(key)
            row[key + "Chars"] = len(val) if isinstance(val, str) else _count(task.get(key + "Chars"))
        usage = task.get("_usage") if isinstance(task.get("_usage"), dict) else {}
        for key in ("inputTokens", "outputTokens"):
            row[key] = _count(usage.get(key))
        row["runtimeMs"] = _duration(row["startedAt"], row["finishedAt"])
        with self._lock, self._db:
            existing = self._db.execute('SELECT * FROM tasks WHERE id = ?', (row["id"],)).fetchone()
            if existing:
                # Replayed stale states must never regress or rewrite a terminal outcome.
                if existing["status"] in _TERMINAL or (existing["status"] == "running" and row["status"] == "queued"):
                    return
                for key in _FIELDS:
                    if row[key] is None:
                        row[key] = existing[key]
            placeholders = ",".join("?" for _ in _FIELDS)
            columns = ",".join('"%s"' % key for key in _FIELDS)
            updates = ",".join('"%s"=excluded."%s"' % (key, key) for key in _FIELDS if key != "id")
            self._db.execute('INSERT INTO tasks (%s) VALUES (%s) ON CONFLICT(id) DO UPDATE SET %s' % (columns, placeholders, updates), tuple(row[k] for k in _FIELDS))

    def recover(self):
        now = datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")
        with self._lock, self._db:
            rows = self._db.execute("SELECT id, startedAt FROM tasks WHERE status IN ('queued', 'running')").fetchall()
            self._db.executemany("UPDATE tasks SET status='interrupted', finishedAt=?, runtimeMs=? WHERE id=?", [(now, None, r["id"]) for r in rows])

    def _where(self, filters):
        clauses = ['"%s" = ?' % _FILTERS[key] for key in filters]
        return (" WHERE " + " AND ".join(clauses) if clauses else ""), list(filters.values())

    def tasks(self, filters):
        selected, limit, cursor = _filters(filters)
        where, args = self._where(selected)
        if cursor:
            # The first bound lets SQLite start at the cursor instead of reading every newer row.
            where += (" AND " if where else " WHERE ") + "(%s <= ? AND (%s < ? OR id < ?))" % (_CREATED, _CREATED)
            args.extend([cursor[0], cursor[0], cursor[1]])
        with self._lock:
            columns = ", ".join('"%s"' % field for field in _FIELDS)
            rows = self._db.execute("SELECT " + columns + " FROM tasks" + where + " ORDER BY " + _CREATED + " DESC, id DESC LIMIT ?", args + [limit + 1]).fetchall()
        next_cursor = None
        if len(rows) > limit:
            row = rows[limit - 1]
            next_cursor = base64.urlsafe_b64encode(json.dumps([row["createdAt"] or "", row["id"]], separators=(',', ':')).encode()).decode()
        return {"tasks": [dict(row) for row in rows[:limit]], "nextCursor": next_cursor}

    def usage(self, filters):
        selected, _, _ = _filters(filters)
        where, args = self._where(selected)
        def empty():
            return {"taskCount": 0, "byStatus": {s: 0 for s in sorted(_STATUSES)}, "runtimeMs": 0, "inputChars": 0, "outputChars": 0, "inputTokens": 0, "outputTokens": 0, "inputTokensMissing": 0, "outputTokensMissing": 0}

        def add_bucket(result, row):
            result["taskCount"] += row[4]
            result["byStatus"][row[0]] += row[4]
            result["runtimeMs"] += row[5]
            result["inputChars"] += row[6]
            result["outputChars"] += row[7]
            result["inputTokens"] += row[8]
            result["outputTokens"] += row[9]
            result["inputTokensMissing"] += row[10]
            result["outputTokensMissing"] += row[11]

        dimensions = ((1, "agentId", "byAgent"), (2, "workflowId", "byWorkflow"), (3, "teamId", "byTeam"))
        totals = empty()
        groups = {name: {} for _, _, name in dimensions}
        sql = (
            "SELECT status, agentId, workflowId, teamId, COUNT(*), "
            "COALESCE(SUM(runtimeMs), 0), COALESCE(SUM(inputChars), 0), COALESCE(SUM(outputChars), 0), "
            "COALESCE(SUM(inputTokens), 0), COALESCE(SUM(outputTokens), 0), "
            "SUM(CASE WHEN inputTokens IS NULL THEN 1 ELSE 0 END), "
            "SUM(CASE WHEN outputTokens IS NULL THEN 1 ELSE 0 END) "
            "FROM tasks" + where + " GROUP BY status, agentId, workflowId, teamId"
        )
        with self._lock:
            for row in self._db.execute(sql, args):
                add_bucket(totals, row)
                for idx, _, name in dimensions:
                    key = row[idx]
                    if key is not None:
                        group = groups[name].setdefault(key, empty())
                        add_bucket(group, row)
        result = {"totals": totals}
        for _, field, name in dimensions:
            result[name] = [{field: key, **group} for key, group in sorted(groups[name].items())]
        return result
