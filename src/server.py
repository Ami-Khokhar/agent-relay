#!/usr/bin/env python3
"""agent-relay: a local HTTP task service for delegating work between coding agents.

The service owns task IDs, queueing, status, timeouts, cancellation, idempotency, and a
registry of adapters. See README.md for the HTTP API and the relay.adapter/v1 contract.
"""
from __future__ import annotations

import errno
import hashlib
import hmac
import http.client
import ipaddress
import json
import logging
import ntpath
import os
import re
import secrets
import signal
import socket
import socketserver
import sqlite3
import stat
import subprocess
import sys
import threading
import time
import uuid
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib import request as urlrequest
from urllib.parse import parse_qs, urlsplit

import pressure
import execution_history
import conversation_history
import delegation_preferences as prefs
from named_sessions import NamedSessions
import native_worker
import update_transaction
import team_git
from teams import COMMUNICATION_CAPABILITIES, EDITING_PURPOSES, MESSAGE_KINDS, TeamError
from team_execution import TeamExecutionError, TeamExecutor
from team_history import TeamHistoryError, export_run_history
from team_worktrees import WorktreeError, checkpoint_for, provision_edit_worktree
from team_wake import TeamWake
from workflows import STEP_ID_RE, WORKFLOW_STATUSES, WorkflowEngine

# The exact starting revision a drain acquire must name, so an updater that
# resolved a different build never holds the shared lock of this one.
DRAIN_COMMIT_RE = re.compile(r"[0-9a-f]{40}$")
# A drain's transaction id, and the creating call's own name for one acquire
# attempt (``requestId``): the same bounded alphabet, so one pattern serves both
# and a replayed acquire can be told apart from the call that created the hold.
DRAIN_TRANSACTION_RE = re.compile(r"[A-Za-z0-9_.~-]{1,128}$")
# Capability: the relay mints 64 hex; requests that name one are compared,
# never trusted, so a replayed or forged capability is refused.
DRAIN_CAPABILITY_RE = re.compile(r"[0-9a-f]{64}$")

ADAPTER_PROTOCOL = "relay.adapter/v1"
INHERITED_ENV = (
    "PATH", "HOME", "USER", "SHELL", "TMPDIR", "LANG", "LC_ALL",
    "SystemRoot", "ComSpec", "PATHEXT",
)
# The relay credential in the environment; a read-only sandboxed task never receives either name.
TOKEN_ENV = ("AGENT_RELAY_TOKEN", "A2A_RELAY_TOKEN")
CREDENTIAL_ENV = (*TOKEN_ENV, "AGENT_RELAY_TOKEN_FILE", "A2A_RELAY_TOKEN_FILE",
                  "AGENT_RELAY_WORKER_TOKEN", "AGENT_RELAY_TEAM_TOKEN")
WORKER_CREDENTIALS = {}  # SHA-256 token -> task id; guarded by LOCK
AGENT_ID_RE = re.compile(r"[A-Za-z0-9_.~-]+")
ENV_NAME_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
TASK_FIELDS = {"agentId", "input", "sessionId", "requestId", "timeoutMs", "cwd", "parentTaskId",
               "waitMs", "options", "readOnly", "doorwayPin", "doorwayAuto", "doorwayState"}
# A role is a named bundle of instructions the owner attaches to a worker in the registry.
ROLE_FIELDS = {"description", "prompt", "promptFile", "delivery", "inputHeader"}
ROLE_DELIVERIES = ("prepend", "adapter")
STATUSES = {"queued", "running", "completed", "failed", "timed_out", "cancelled"}
NATIVE_REQUESTS_ONLY = {"error": "native_relay_required",
                        "message": "This Python relay does not track requests. Post the message without "
                                   "requestKind or replyTo and read answers with get_team_inbox."}
# On POSIX each adapter runs in its own process group so cancellation reaches descendants.
PROCESS_GROUPS = os.name == "posix"
# Seconds to wait for adapter pipes to drain after the adapter process has exited.
COLLECT_GRACE_S = 2.0
# macOS ships sandbox-exec; a readOnly profile with "sandbox": true needs it.
SANDBOX_EXEC = "/usr/bin/sandbox-exec"
# Seconds to wait for each git call that locates the git metadata of a sandboxed task's cwd.
GIT_TIMEOUT_S = 5


def _trusted_git_paths(os_name=None):
    """The absolute paths of the real git installations the relay may run, for this OS.

    It never searches PATH. On POSIX these are the system directories, which a task running as the
    relay's user cannot replace. On Windows it is the machine-wide Git for Windows installation,
    whose directory the relay's own tasks cannot write; a per-user install lives under the user's
    profile, where a task could plant a git, so it is refused like any other location and needs
    AGENT_RELAY_GIT. ProgramFiles must be an absolute path: a relative value would resolve a
    candidate against the relay's working directory, which a task may be able to write. An unset
    or relative ProgramFiles leaves the list empty, which reports an unknown revision.
    Windows paths are built with ntpath so the list names them the same on any host.
    """
    if (os.name if os_name is None else os_name) != "nt":
        return ("/usr/bin/git", "/bin/git")
    programs = os.environ.get("ProgramFiles")
    if not programs or not ntpath.isabs(programs):
        return ()
    return (ntpath.join(programs, "Git", "cmd", "git.exe"),)


# Where the relay looks for git when the owner names none (AGENT_RELAY_GIT). It never searches PATH.
TRUSTED_GIT_PATHS = _trusted_git_paths()


def _log(message, err=False):
    """One UTC ISO 8601 timestamped line for the relay's stdout/stderr log streams.

    MCP autostart and launchd capture these streams in relay.log; systemd uses its journal.
    Both streams carry the prefix so each event can be placed in time.
    """
    stamp = datetime.now(timezone.utc).isoformat(timespec="seconds")
    print(f"{stamp} {message}", file=sys.stderr if err else sys.stdout, flush=True)


def _startup_error(message):
    _log(message, err=True)
    raise SystemExit(1)


def _env(*names, default=None):
    """Return the first non-empty environment value among ``names``.

    The canonical prefix is AGENT_RELAY_; the historical A2A_RELAY_ names are kept as
    aliases so existing setups keep working.
    """
    for name in names:
        value = os.environ.get(name)
        if value is not None and value != "":
            return value
    return default


def _positive_int(default, *names):
    raw = _env(*names)
    if raw is None:
        return default
    try:
        value = int(raw)
    except ValueError:
        _startup_error(f"{names[0]} must be a positive integer")
    if value <= 0:
        _startup_error(f"{names[0]} must be a positive integer")
    return value


def _non_negative_int(default, *names):
    raw = _env(*names)
    if raw is None:
        return default
    try:
        value = int(raw)
    except ValueError:
        _startup_error(f"{names[0]} must be a non-negative integer")
    if value < 0:
        _startup_error(f"{names[0]} must be a non-negative integer")
    return value


HOST = _env("AGENT_RELAY_HOST", "A2A_RELAY_HOST", default="127.0.0.1")
PORT = _positive_int(43124, "AGENT_RELAY_PORT", "A2A_RELAY_PORT")
MAX_BODY = _positive_int(1_048_576, "AGENT_RELAY_MAX_BODY_BYTES", "A2A_RELAY_MAX_BODY_BYTES")
# 15 minutes: real coding tasks routinely run for several minutes.
TIMEOUT_MS = _positive_int(900_000, "AGENT_RELAY_TIMEOUT_MS", "A2A_RELAY_TIMEOUT_MS")
# 0 disables the hard cap; a positive value rejects larger per-agent/request timeouts.
MAX_TIMEOUT_MS = _non_negative_int(0, "AGENT_RELAY_MAX_TIMEOUT_MS", "A2A_RELAY_MAX_TIMEOUT_MS")
MAX_WAIT_MS = _positive_int(600_000, "AGENT_RELAY_MAX_WAIT_MS", "A2A_RELAY_MAX_WAIT_MS")
MAX_OUTPUT = _positive_int(262_144, "AGENT_RELAY_MAX_OUTPUT_BYTES", "A2A_RELAY_MAX_OUTPUT_BYTES")
MAX_TASKS = _positive_int(1000, "AGENT_RELAY_MAX_TASKS", "A2A_RELAY_MAX_TASKS")
MAX_ACTIVE = _positive_int(4, "AGENT_RELAY_MAX_ACTIVE", "A2A_RELAY_MAX_ACTIVE")
MAX_COMMAND_INPUT = _positive_int(65_536, "AGENT_RELAY_MAX_COMMAND_INPUT_BYTES",
                                  "A2A_RELAY_MAX_COMMAND_INPUT_BYTES")
# A role's instructions are loaded with the registry and ride on every task of that worker, so
# they are bounded like other registry text that reaches an agent.
MAX_ROLE_PROMPT = _positive_int(32_768, "AGENT_RELAY_MAX_ROLE_PROMPT_BYTES",
                                "A2A_RELAY_MAX_ROLE_PROMPT_BYTES")
# A workflow document declares at most this many steps, and the relay stores at most this many
# runs (the oldest finished one is evicted, as tasks are).
MAX_STEPS = _positive_int(64, "AGENT_RELAY_MAX_STEPS", "A2A_RELAY_MAX_STEPS")
MAX_WORKFLOWS = _positive_int(200, "AGENT_RELAY_MAX_WORKFLOWS", "A2A_RELAY_MAX_WORKFLOWS")
MAX_FOREACH = _positive_int(32, "AGENT_RELAY_MAX_FOREACH", "A2A_RELAY_MAX_FOREACH")
# Workflow journals are state, not configuration: they live beside relay.log, not beside the token.
STATE_DIR = Path(_env("AGENT_RELAY_STATE_DIR", "A2A_RELAY_STATE_DIR")
                 or Path.home() / ".local" / "state" / "agent-relay")
NAMED_SESSIONS = NamedSessions(STATE_DIR / "named-sessions.json")
EXECUTION_HISTORY = None

def _record_history(task):
    if EXECUTION_HISTORY is not None:
        EXECUTION_HISTORY.record(task)

def _record_history_transition(task):
    try:
        _record_history(task)
    except sqlite3.Error:
        _log("error: could not record execution history transition", err=True)


def _adapter_usage(value):
    if "usage" not in value:
        return None
    usage = value["usage"]
    if (not isinstance(usage, dict) or set(usage) - {"inputTokens", "outputTokens"}
            or any(type(v) is not int or v < 0 for v in usage.values())):
        raise ValueError("Adapter response usage must contain non-negative integer token counts")
    return dict(usage)

# Device pressure: stop active runs when the host reaches critical, checking this often. The
# guard decides nothing on an idle relay, so an unused relay never shells out to probe.
PRESSURE_GUARD = pressure.guard_enabled()
PRESSURE_INTERVAL_MS = _positive_int(5000, "AGENT_RELAY_PRESSURE_INTERVAL_MS",
                                     "A2A_RELAY_PRESSURE_INTERVAL_MS")
# Validate the optional temperature threshold before serving; snapshots read it per sample.
try:
    pressure.temperature_warn_c()
except ValueError as error:
    _startup_error(str(error))
# How long the verdict must stay critical before the guard stops a run; 0 stops at once. Read
# once, at startup, so a bad value stops the relay before any run starts instead of being
# noticed in the middle of one.
try:
    PRESSURE_HOLD_MS = pressure.guard_hold_ms()
except ValueError as error:
    _startup_error(str(error))
# Validate the admission setting at startup so a bad value stops the relay before any run
# can be submitted; pressure snapshots read the setting again for each sample.
try:
    pressure.admit_below()
except ValueError as error:
    _startup_error(str(error))
# Terminal tasks (their input, output, error, and cwd) are dropped this long after they finish;
# 0 keeps them until they are evicted for space or the relay restarts.
TASK_RETENTION_MS = _non_negative_int(0, "AGENT_RELAY_TASK_RETENTION_MS",
                                      "A2A_RELAY_TASK_RETENTION_MS")
# Recursive delegation: how many levels below a root task, and how many tasks one root's tree
# may create in total. 0 depth rejects every task that names a parentTaskId.
MAX_DELEGATION_DEPTH = _non_negative_int(2, "AGENT_RELAY_MAX_DELEGATION_DEPTH",
                                         "A2A_RELAY_MAX_DELEGATION_DEPTH")
MAX_DELEGATED_TASKS = _positive_int(20, "AGENT_RELAY_MAX_DELEGATED_TASKS",
                                    "A2A_RELAY_MAX_DELEGATED_TASKS")
EXPLICIT_CONFIG = _env("AGENT_RELAY_AGENTS_FILE", "A2A_AGENTS_FILE")
# Listening beyond loopback exposes an unencrypted API; it needs a conspicuous opt-in.
ALLOW_NON_LOOPBACK = _env("AGENT_RELAY_UNSAFE_ALLOW_NON_LOOPBACK",
                          "A2A_RELAY_UNSAFE_ALLOW_NON_LOOPBACK") == "1"
ALLOWED_ORIGINS = {origin.strip() for origin in (
    _env("AGENT_RELAY_ALLOWED_ORIGINS", "A2A_RELAY_ALLOWED_ORIGINS", default="").split(","))
    if origin.strip()}
TOKEN = ""

LOCK = threading.RLock()
REGISTRY_PATH = ""
TASK_CONDITION = threading.Condition(LOCK)
AGENTS = {}
REGISTRY_ROLES = {}
TASKS = {}
REQUEST_IDS = {}
QUEUE = []
ACTIVE = 0
# Team credentials are deliberately process-local capabilities. A restart invalidates them;
# the owner can mint a replacement for one participant without exposing the owner token.
TEAM_CREDENTIALS = {}
TEAM_CREDENTIALS_LOCK = threading.Lock()
TEAM_STORE = None
TEAM_STATE_LOCK = None
TEAM_EXECUTOR = None
TEAM_WAKER = None
TEAM_RECONCILER_STARTED = False
TEAM_RECOVERY_DONE = False
TEAM_RECONCILER_STOP = threading.Event()
TEAM_DISPATCH_CONTEXT = threading.local()
# The held shared lock during a safe update: None when no drain is held, else a
# dict bound to one transaction, one exact starting revision and one opaque
# capability. Guarded by LOCK, so admission and drain decisions share it.
DRAIN = None
# The update-state decision loaded once at startup before any work is served:
# None when admission is open, else a dict naming the transaction and reason an
# activation barrier or live update transaction holds admission closed. A
# stale, malformed or incomplete barrier fails closed, never silently open.
UPDATE_BARRIER = None
SHUTTING_DOWN = False
_WARNED_FALLBACK = False
UNKNOWN_REVISION = {"commit": "unknown", "short": "unknown", "date": "unknown"}
REVISION = UNKNOWN_REVISION
# Where this relay's own code lives, so /healthz can read the update status
# scripts/update.sh records for this checkout.
CHECKOUT_ROOT = str(Path(__file__).resolve().parent.parent)


def _trusted_git():
    """The absolute path of the git the relay runs, or None when it has none. Call once, at startup.

    The relay runs git outside any sandbox (to locate a repository's metadata, and for its own
    revision), as the user a read-only task runs as. A task may write anywhere outside the trees it
    protects, so a git found through PATH could be one the task planted. The relay therefore never
    searches PATH: the owner may name git in AGENT_RELAY_GIT (read here, from the relay's own
    environment, which a task cannot change), else the first of TRUSTED_GIT_PATHS that is an
    executable file. The owner's choice must be an absolute path to an executable file, or the
    relay exits; it should be a file the agents cannot write.
    """
    override = _env("AGENT_RELAY_GIT")
    if override is not None:
        if not (os.path.isabs(override) and os.path.isfile(override) and os.access(override, os.X_OK)):
            _startup_error("AGENT_RELAY_GIT must be an absolute path to an executable file")
        return override
    return next((path for path in TRUSTED_GIT_PATHS
                 if os.path.isfile(path) and os.access(path, os.X_OK)), None)


TRUSTED_GIT = _trusted_git()


def _git_env():
    """The environment git runs in: a fixed PATH, the relay's HOME and no configuration but the repository's.

    Built from nothing, so no variable of the relay's reaches git: not a GIT_* one that could point
    it at another repository or a hostile config, and not DEVELOPER_DIR or the like, which would
    redirect the /usr/bin/git shim on macOS. The system and the global configuration are switched
    off: a read-only task can write ~/.gitconfig, so git must not read it. Cost: a repository that
    needs safe.directory from the global configuration is refused, and the task fails closed.
    """
    env = {"PATH": "/usr/bin:/bin", "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull}
    if os.environ.get("HOME"):
        env["HOME"] = os.environ["HOME"]
    return env


def deployed_revision(root):
    """Commit and commit date of the git checkout at ``root``.

    Every field is "unknown" when ``root`` is not the top of a git checkout or git cannot
    answer, so a missing git never stops the relay from starting. git is the trusted one, in the
    minimal environment (see _trusted_git and _git_env): a git planted on PATH must not run at startup.
    """
    if TRUSTED_GIT is None or not os.path.exists(os.path.join(root, ".git")):
        return dict(UNKNOWN_REVISION)
    try:
        result = subprocess.run([TRUSTED_GIT, "-C", root, "log", "-1", "--format=%H%n%h%n%cI"],
                                env=_git_env(), stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=5)
        if result.returncode != 0:
            return dict(UNKNOWN_REVISION)
        commit, short, date = result.stdout.splitlines()
    except (OSError, subprocess.SubprocessError, ValueError):
        return dict(UNKNOWN_REVISION)
    return {"commit": commit, "short": short, "date": date}


def update_status(root):
    """The last `scripts/update.sh` attempt recorded for the checkout at ``root``, or None.

    The script writes it beside the pending-restart marker it already keeps in ``.git``, so a
    deferred restart or a failed pull reaches /healthz instead of only the log. Anything
    unreadable or not a plain regular file — no run yet, a checkout without one, a symlink, a
    FIFO, a directory, a foreign shape — reports as no attempt rather than failing a health
    check: a special file would block the open, and /healthz must never hang a thread.
    """
    path = os.path.join(root, ".git", "agent-relay-update-status.json")
    try:
        info = os.lstat(path)
        if not stat.S_ISREG(info.st_mode) or info.st_size > 64 * 1024:
            return None
        with open(path, "r", encoding="utf-8") as handle:
            value = json.load(handle)
    except (OSError, ValueError):
        return None
    if not isinstance(value, dict):
        return None
    known = ("at", "outcome", "from", "to", "pendingRestart", "reason")
    return {key: value[key] for key in known if key in value} or None


def now_iso():
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


def visible(task, include_input=False):
    """The task as clients see it. The prompt is left out unless asked for: callers already
    hold it, and echoing it on every poll fills their context. inputChars is always there.

    Rendered while LOCK is held, because every write to a live task dict holds it: the dispatch
    side stamps _deadline/startedAt before the worker thread exists, the worker side stamps
    finishedAt/output as it finishes, and a render that walked the dict outside the lock could
    raise "dictionary changed size during iteration" and turn an ordinary poll into a 500.
    LOCK is reentrant, so a caller that already holds it stays correct, and the body then
    describes one snapshot no writer can half-update.
    See "Every write to a live task dict holds LOCK" in docs/decisions.md.
    """
    with LOCK:
        snapshot = {key: value for key, value in task.items()
                    if not key.startswith("_") and key != "input"}
        snapshot["inputChars"] = len(task["input"])
        if include_input:
            snapshot["input"] = task["input"]
    return snapshot


def default_config_path():
    """Prefer a per-user registry, then the one inside the checkout."""
    global _WARNED_FALLBACK
    user = Path.home() / ".config" / "agent-relay" / "agents.json"
    repo = Path(__file__).resolve().parent.parent / "config" / "agents.json"
    if user.exists():
        return user
    if not _WARNED_FALLBACK:
        _log(f"warning: user registry not found at {user}; falling back to {repo}", err=True)
        _WARNED_FALLBACK = True
    return repo


def config_path():
    if EXPLICIT_CONFIG:
        return Path(EXPLICIT_CONFIG)
    return default_config_path()


def token_path():
    explicit = _env("AGENT_RELAY_TOKEN_FILE", "A2A_RELAY_TOKEN_FILE")
    return Path(explicit) if explicit else Path.home() / ".config" / "agent-relay" / "token"


def load_token():
    """Return the API credential: AGENT_RELAY_TOKEN, else the token file (created 0600 if absent).

    Raises ValueError when the token file is a symlink, is empty, or (on POSIX) is accessible
    to other users. The mode is checked on the opened descriptor, not on the path.
    """
    value = (_env("AGENT_RELAY_TOKEN", "A2A_RELAY_TOKEN") or "").strip()
    if value:
        return value
    path = token_path()
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    try:
        fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    except FileExistsError:
        pass
    else:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(secrets.token_urlsafe(32) + "\n")
    if path.is_symlink():  # checked everywhere; O_NOFOLLOW also closes the race on POSIX
        raise ValueError(f"token file {path} is a symlink; replace it with a regular file")
    fd = os.open(str(path), os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
    with os.fdopen(fd, "r", encoding="utf-8") as handle:
        if os.name == "posix" and os.fstat(handle.fileno()).st_mode & 0o077:
            raise ValueError(f"token file {path} is accessible to other users; run: chmod 600 {path}")
        value = handle.read().strip()
    if not value:
        raise ValueError(f"token file {path} is empty; delete it to generate a new token, "
                         "or set AGENT_RELAY_TOKEN")
    return value


def token_location():
    """Where the relay reads its API token from, as a 401 message can print it.

    The default path appears in its documented ``~`` form beside the absolute path the relay
    opened, so a caller can recognise it either way; a configured file names the default too.
    """
    path = token_path()
    default = Path.home() / ".config" / "agent-relay" / "token"
    if path == default:
        return f"~/.config/agent-relay/token ({path})"
    return f"{path} (default ~/.config/agent-relay/token)"


def unauthorized_message():
    """The message of the 401 a caller gets without the bearer token.

    A bare refusal sends a tool hunting through the config directory for a credential it
    cannot name, so the reply says where the relay takes the token from.
    """
    return ("send Authorization: Bearer <token>; the relay takes it from AGENT_RELAY_TOKEN, "
            f"else the token file {token_location()}")


def is_loopback(host):
    if host == "localhost":
        return True
    try:
        address = ipaddress.ip_address(host)
    except ValueError:
        return False
    # A dual-stack socket reports IPv4 clients as ::ffff:a.b.c.d.
    mapped = getattr(address, "ipv4_mapped", None)
    return address.is_loopback or bool(mapped and mapped.is_loopback)


def _check_options(agent_id, options):
    """Raise ValueError unless ``options`` maps option names to {value: [args]} objects."""
    def bad(problem):
        return ValueError(f"Invalid options: agent {agent_id}: {problem}")

    if not isinstance(options, dict):
        raise bad("options must be an object")
    for name, values in options.items():
        if not name:
            raise bad("option names must be non-empty strings")
        if not isinstance(values, dict):
            raise bad(f"option {name} must be an object")
        if not values:
            raise bad(f"option {name} must declare at least one value")
        for value, args in values.items():
            if not value:
                raise bad(f"option {name} has an empty value name")
            if not isinstance(args, list) or not all(isinstance(item, str) for item in args):
                raise bad(f"option {name} value {value} must be an array of strings")


def _check_read_only(agent_id, agent_type, profile):
    """Raise ValueError unless ``profile`` is a readOnly profile that enforces something.

    A profile is {"args": [...], "sandbox": bool, "inputSeparator": str}. ``inputSeparator`` is the
    argument the relay puts before the task input. Only a command agent gets its input on the command
    line, so a stdio agent may not declare one.
    """
    def bad(problem):
        return ValueError(f"Invalid readOnly: agent {agent_id}: {problem}")

    if not isinstance(profile, dict):
        raise bad("readOnly must be an object")
    unknown = sorted(set(profile) - {"args", "sandbox", "inputSeparator"})
    if unknown:
        raise bad(f"readOnly has an unknown field {unknown[0]} (allowed: args, sandbox, inputSeparator)")
    if "inputSeparator" in profile:
        if agent_type != "command":
            raise bad("readOnly inputSeparator needs a command agent: a stdio agent gets its input on stdin")
        if not isinstance(profile["inputSeparator"], str) or not profile["inputSeparator"]:
            raise bad("readOnly inputSeparator must be a non-empty string")
    args = profile.get("args", [])
    if not isinstance(args, list) or not all(isinstance(item, str) for item in args):
        raise bad("readOnly args must be an array of strings")
    sandbox = profile.get("sandbox", False)
    if not isinstance(sandbox, bool):
        raise bad("readOnly sandbox must be true or false")
    if not args and not sandbox:
        raise bad("readOnly must set args, sandbox, or both; an empty profile would enforce nothing")


def _role_instructions(role_id, spec, base_dir):
    """Read one role's instructions from ``prompt`` or ``promptFile``. Raises ValueError.

    A relative ``promptFile`` resolves against the registry file, so both move together.
    """
    prompt, prompt_file = spec.get("prompt"), spec.get("promptFile")
    if (prompt is None) == (prompt_file is None):
        raise ValueError(f"Invalid role {role_id}: set exactly one of prompt or promptFile")
    if prompt is not None:
        if not isinstance(prompt, str):
            raise ValueError(f"Invalid role {role_id}: prompt must be a string")
        return prompt
    if not isinstance(prompt_file, str) or not prompt_file:
        raise ValueError(f"Invalid role {role_id}: promptFile must be a non-empty string")
    path = Path(prompt_file) if os.path.isabs(prompt_file) else Path(base_dir) / prompt_file
    try:
        return path.read_text(encoding="utf-8")
    except OSError as exc:
        raise ValueError(f"Invalid role {role_id}: cannot read promptFile {path}: "
                         f"{exc.strerror or exc}") from exc
    except UnicodeDecodeError as exc:
        raise ValueError(f"Invalid role {role_id}: promptFile {path} is not UTF-8 text") from exc


def _load_roles(config, base_dir):
    """Resolve the registry's top-level ``roles`` map into ``role id -> role``. Raises ValueError.

    Instructions are read once per load, and stay in the entry's private ``_role`` field: they are
    never part of a task record or of the agent listing.
    """
    raw = config.get("roles")
    if raw is None:
        return {}
    if not isinstance(raw, dict):
        raise ValueError("Invalid roles: config.roles must be an object")
    roles = {}
    for role_id, spec in raw.items():
        if not isinstance(role_id, str) or not AGENT_ID_RE.fullmatch(role_id):
            raise ValueError(f"Invalid role id: {role_id!r}")
        if not isinstance(spec, dict):
            raise ValueError(f"Invalid role {role_id}: must be an object")
        unknown = sorted(set(spec) - ROLE_FIELDS)
        if unknown:
            raise ValueError(f"Invalid role {role_id}: unknown field {unknown[0]} "
                             f"(allowed: {', '.join(sorted(ROLE_FIELDS))})")
        description = spec.get("description")
        if not isinstance(description, str) or not description.strip():
            raise ValueError(f"Invalid role {role_id}: description must be a non-empty string")
        instructions = _role_instructions(role_id, spec, base_dir).strip()
        if not instructions:
            raise ValueError(f"Invalid role {role_id}: the instructions are empty")
        size = len(instructions.encode("utf-8"))
        if size > MAX_ROLE_PROMPT:
            raise ValueError(f"Invalid role {role_id}: the instructions are {size} bytes, over "
                             f"AGENT_RELAY_MAX_ROLE_PROMPT_BYTES ({MAX_ROLE_PROMPT})")
        delivery = spec.get("delivery", "prepend")
        if delivery not in ROLE_DELIVERIES:
            raise ValueError(f"Invalid role {role_id}: delivery must be "
                             f"{' or '.join(ROLE_DELIVERIES)}")
        header = spec.get("inputHeader")
        if header is not None and (not isinstance(header, str) or not header.strip()):
            raise ValueError(f"Invalid role {role_id}: inputHeader must be a non-empty string")
        if header is not None and delivery == "adapter":
            # The header sits between the instructions and the input, which only the relay's own
            # composition has a place for: adapter delivery leaves the input untouched, so a header
            # here would be silently dropped.
            raise ValueError(f"Invalid role {role_id}: inputHeader needs \"delivery\": "
                             "\"prepend\", because adapter delivery sends the instructions "
                             "without touching the input")
        roles[role_id] = {"id": role_id, "description": description.strip(),
                          "instructions": instructions, "delivery": delivery,
                          "inputHeader": header.strip() if header else None}
    return roles


def load_registry(path, with_roles=False):
    with open(path, "r", encoding="utf-8") as handle:
        config = json.load(handle)
    if not isinstance(config, dict) or not isinstance(config.get("agents"), list):
        raise ValueError("config.agents must be an array")
    roles = _load_roles(config, os.path.dirname(os.path.abspath(path)))
    agents = {}
    for raw in config["agents"]:
        if not isinstance(raw, dict):
            raise ValueError("Invalid agent entry")
        agent_id = raw.get("id")
        agent_type = raw.get("type") or ("command" if raw.get("command") else "http")
        if not isinstance(agent_id, str) or not AGENT_ID_RE.fullmatch(agent_id) or agent_id in agents:
            raise ValueError(f"Invalid or duplicate agent: {agent_id}")
        if agent_type in ("command", "stdio"):
            args = raw.get("args", [])
            if (not isinstance(raw.get("command"), str) or not isinstance(args, list)
                    or not all(isinstance(item, str) for item in args)):
                raise ValueError(f"Invalid {agent_type} agent: {agent_id}")
        inherit = raw.get("inheritEnv")
        if inherit is not None and (not isinstance(inherit, list) or not all(
                isinstance(item, str) and ENV_NAME_RE.fullmatch(item) for item in inherit)):
            raise ValueError(f"Invalid inherited environment: {agent_id}")
        env = raw.get("env")
        if env is not None and (not isinstance(env, dict)
                                or not all(isinstance(item, str) for item in env.values())):
            raise ValueError(f"Invalid agent env: {agent_id}")
        agent_timeout = raw.get("timeoutMs")
        if agent_timeout is not None and (isinstance(agent_timeout, bool)
                                          or not isinstance(agent_timeout, int) or agent_timeout <= 0):
            raise ValueError(f"Invalid agent timeout: {agent_id}")
        if agent_timeout is not None and MAX_TIMEOUT_MS and agent_timeout > MAX_TIMEOUT_MS:
            raise ValueError(
                f"agent {agent_id} timeoutMs exceeds A2A_RELAY_MAX_TIMEOUT_MS ({MAX_TIMEOUT_MS})")
        cwd = raw.get("cwd")
        if cwd is not None and not isinstance(cwd, str):
            raise ValueError(f"Invalid agent cwd: {agent_id}")
        allowed_roots = raw.get("allowedRoots")
        if allowed_roots is not None and (not isinstance(allowed_roots, list)
                                          or not all(isinstance(item, str) and item
                                                     for item in allowed_roots)):
            raise ValueError(f"Invalid allowedRoots: {agent_id}")
        if agent_type == "http":
            url = raw.get("url")
            if not isinstance(url, str) or urlsplit(url).scheme not in ("http", "https"):
                raise ValueError(f"Invalid HTTP agent: {agent_id}")
            if (urlsplit(url).scheme == "http" and not is_loopback(urlsplit(url).hostname or "")
                    and raw.get("allowInsecureHttp") is not True):
                raise ValueError(
                    f"HTTP agent {agent_id} would send prompts in cleartext to a non-loopback host; "
                    "use https or set \"allowInsecureHttp\": true")
        if raw.get("options") is not None:
            if agent_type == "http":
                raise ValueError(f"Invalid options: agent {agent_id}: options need a command or stdio agent")
            _check_options(agent_id, raw["options"])
        if raw.get("readOnly") is not None:
            if agent_type == "http":
                raise ValueError(f"Invalid readOnly: agent {agent_id}: readOnly needs a command or stdio agent")
            _check_read_only(agent_id, agent_type, raw["readOnly"])
        delegate_to = raw.get("delegateTo")
        if delegate_to is not None and (not isinstance(delegate_to, list) or not all(
                isinstance(item, str) for item in delegate_to)):
            raise ValueError(f"Invalid delegateTo: {agent_id}")
        communication_default = _default_communication(agent_type)
        communication = raw.get("communication", communication_default)
        if not isinstance(communication, str) or communication not in COMMUNICATION_CAPABILITIES:
            raise ValueError(
                f"Invalid communication: agent {agent_id}: {communication!r} is not one of "
                f"{', '.join(COMMUNICATION_CAPABILITIES)} (default: {communication_default})")
        if agent_type == "http" and communication != "none":
            raise ValueError(f"Invalid communication: agent {agent_id}: HTTP adapters do not have a worker MCP channel")
        # Discovery metadata: the listing returns it, no execution path reads it. Both fields
        # are stored trimmed, so the listed value is exactly the value that was validated.
        metadata = {}
        model = raw.get("model")
        if model is not None:
            if not isinstance(model, str) or not model.strip():
                raise ValueError(
                    f"Invalid model: agent {agent_id}: model must be a non-blank string")
            metadata["model"] = model.strip()
        tags = raw.get("tags")
        if tags is not None:
            if not isinstance(tags, list):
                raise ValueError(f"Invalid tags: agent {agent_id}: tags must be an array of "
                                 "non-blank strings")
            for index, item in enumerate(tags):
                if not isinstance(item, str) or not item.strip():
                    raise ValueError(f"Invalid tags: agent {agent_id}: tags[{index}] must be a "
                                     "non-blank string")
            metadata["tags"] = [item.strip() for item in tags]
        role = raw.get("role")
        declared_roles = raw.get("roles")
        if role is not None and declared_roles is not None:
            raise ValueError(f"Invalid roles: agent {agent_id}: set roles or role, not both")
        if declared_roles is None:
            if role is not None and not isinstance(role, str):
                raise ValueError(f"Invalid roles: agent {agent_id}: role must be a string")
            declared_roles = [] if role is None else [role]
        else:
            if (not isinstance(declared_roles, list) or not declared_roles
                    or not all(isinstance(item, str) for item in declared_roles)):
                raise ValueError(f"Invalid roles: agent {agent_id}: roles must be a non-empty "
                                 "array of role ids")
            if len(set(declared_roles)) != len(declared_roles):
                duplicate = next(item for item in declared_roles
                                 if declared_roles.count(item) > 1)
                raise ValueError(f"Invalid roles: agent {agent_id}: duplicate role {duplicate}")
        for role_id in declared_roles:
            if role_id not in roles:
                raise ValueError(f"Invalid roles: agent {agent_id}: the registry defines no role "
                                 f"{role_id} (defined: {', '.join(sorted(roles)) or 'none'})")
            if roles[role_id]["delivery"] == "adapter" and agent_type == "command":
                raise ValueError(
                    f"Invalid roles: agent {agent_id}: role {role_id} asks for \"delivery\": "
                    "\"adapter\", and a command agent receives its input on the command line")
        caps = raw.get("capabilities")
        if caps is not None and (not isinstance(caps, dict)
                                 or not all(isinstance(item, bool) for item in caps.values())):
            raise ValueError(f"Invalid agent capabilities: {agent_id}")
        if isinstance(caps, dict) and (caps.get("newTasks") is False
                                       or caps.get("nativeSessions") is True
                                       or caps.get("streaming") is True):
            raise ValueError(f"Unsupported agent capabilities: {agent_id}")
        if agent_type not in ("command", "stdio", "http"):
            raise ValueError(f"Unknown adapter: {agent_type}")
        merged = {"newTasks": True, "nativeSessions": False, "streaming": False}
        if isinstance(caps, dict):
            merged.update(caps)
        entry = {**raw, **metadata, "type": agent_type, "args": raw.get("args", []),
                 "communication": communication,
                 "capabilities": merged,
                 "_roles": [roles[role_id] for role_id in declared_roles],
                 "_role": roles[declared_roles[0]] if declared_roles else None}
        entry.pop("role", None)
        entry["roles"] = declared_roles
        agents[agent_id] = entry
    return (agents, roles) if with_roles else agents


def reload_registry():
    """Reload the registry from disk. Raises on an invalid file; callers keep the old one."""
    global AGENTS, REGISTRY_ROLES, REGISTRY_PATH
    path = config_path()
    agents, roles = load_registry(str(path), with_roles=True)
    with LOCK:
        AGENTS = agents
        REGISTRY_ROLES = roles
        REGISTRY_PATH = str(path)
    return path


def environment(agent):
    env = {}
    for key in INHERITED_ENV:
        if key in os.environ:
            env[key] = os.environ[key]
    for key in agent.get("inheritEnv") or []:
        if key in os.environ:
            env[key] = os.environ[key]
    env.update(agent.get("env") or {})
    env["A2A_ADAPTER_PROTOCOL"] = ADAPTER_PROTOCOL
    return env


def _relay_url():
    """The loopback URL a worker harness uses to reach this relay."""
    host = HOST
    if host in ("", "0.0.0.0", "::"):
        host = "127.0.0.1"
    elif ":" in host and not host.startswith("["):
        host = f"[{host}]"
    return f"http://{host}:{PORT}"


def _write_team_mcp_config(task):
    """Write the task's private MCP client config and return its path.

    The file holds only the participant capability, never the owner token. It is keyed by the
    task id so two participants never share one, and lives under the private state directory.
    """
    directory = Path(STATE_DIR) / "mcp"
    directory.mkdir(parents=True, exist_ok=True, mode=0o700)
    try:
        os.chmod(directory, 0o700)
    except OSError:
        pass
    path = directory / f"{task['id']}.json"
    document = {
        "mcpServers": {
            "agent-relay": {
                "command": sys.executable,
                "args": [str(Path(__file__).resolve().with_name("mcp_server.py"))],
                "env": {
                    "AGENT_RELAY_URL": _relay_url(),
                    "AGENT_RELAY_TEAM_TOKEN": task["_team_token"],
                    "AGENT_RELAY_TEAM_ID": task["_team_id"],
                    "AGENT_RELAY_TEAM_PARTICIPANT_ID": task["_team_participant_id"],
                },
            },
        },
    }
    data = json.dumps(document).encode("utf-8")
    task["_mcp_config_path"] = str(path)
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(descriptor, "wb") as handle:
        handle.write(data)
    os.chmod(path, 0o600)
    return path


def _remove_team_mcp_config(task):
    """Remove a task's private MCP config, if one was written. Never log its path or contents."""
    path = task.pop("_mcp_config_path", None)
    if not path:
        return
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass
    except OSError:
        pass


def task_environment(agent, task):
    env = environment(agent)
    team_token = task.get("_team_token")
    for name in CREDENTIAL_ENV:
        env.pop(name, None)
    worker_token = task.get("_worker_token")
    if worker_token:
        env["AGENT_RELAY_WORKER_TOKEN"] = worker_token
        env["AGENT_RELAY_URL"] = _relay_url()
    if team_token:
        # A team task needs its participant capability, never the Relay owner capability,
        # even when the registry asks to inherit or set one of those variables.
        for name in (*TOKEN_ENV, "AGENT_RELAY_TEAM_TOKEN"):
            env.pop(name, None)
        env["AGENT_RELAY_TEAM_TOKEN"] = team_token
        env["AGENT_RELAY_TEAM_ID"] = task["_team_id"]
        env["AGENT_RELAY_TEAM_PARTICIPANT_ID"] = task["_team_participant_id"]
        env["AGENT_RELAY_URL"] = _relay_url()
        if task.get("_team_communication") != "none":
            env["AGENT_RELAY_MCP_CONFIG"] = str(_write_team_mcp_config(task))
    if task.get("_sandbox"):
        # A read-only agent must not hold the relay credential, even when the owner passes it
        # through (inheritEnv or env) for the agent's ordinary runs.
        for name in TOKEN_ENV:
            env.pop(name, None)
    # Lets the relay's MCP tools (or any client) attribute delegated work to this task.
    env["AGENT_RELAY_PARENT_TASK_ID"] = task["id"]
    return env


def adapter_request(task, agent=None):
    """The relay.adapter/v1 document for one task.

    ``input`` is what the agent should work on, with a prepending role's instructions already
    composed into it. A ``delivery: adapter`` role travels as its own ``role`` field, which an
    adapter may pass to the harness as a system prompt or ignore; no role in force means no field,
    so a registry without roles produces the same document as before.
    """
    document = {
        "protocolVersion": ADAPTER_PROTOCOL,
        "task": {
            "id": task["id"],
            "sessionId": task["sessionId"],
            "input": _composed_input(agent, task["input"], _task_role(agent, task),
                                     bool(task.get("_team_role_precomposed"))),
            "timeoutMs": task["timeoutMs"],
        },
    }
    role = _task_role(agent, task)
    if role is not None and role["delivery"] == "adapter":
        document["role"] = {"id": role["id"], "instructions": role["instructions"]}
    return document


class _Capture:
    """Bounds combined adapter output to a byte budget."""

    def __init__(self, limit):
        self.limit = limit
        self.captured = 0
        self.truncated = False
        self.lock = threading.Lock()

    def feed(self, chunk):
        with self.lock:
            remaining = self.limit - self.captured
            if remaining <= 0:
                self.truncated = True
                return b""
            kept = chunk[:remaining]
            self.captured += len(kept)
            if len(kept) < len(chunk):
                self.truncated = True
            return kept


class _Tail:
    """Keeps the last ``limit`` bytes a stream printed, for the timeout diagnostic.

    ``_Capture`` keeps the head of a stream, which is what the other paths report; a timeout
    instead needs the last words an agent printed, so the same bytes go through here too.
    """

    def __init__(self, limit):
        self.limit = limit
        self.buffer = bytearray()

    def feed(self, chunk):
        self.buffer += chunk
        over = len(self.buffer) - self.limit
        if over > 0:
            del self.buffer[:over]

    def text(self):
        return bytes(self.buffer).decode("utf-8", "replace").strip()


def _pump(stream, sink, capture, tail):
    # read1 returns what is available; read(n) would wait for n bytes or EOF.
    read = getattr(stream, "read1", stream.read)

    def run():
        try:
            while True:
                chunk = read(65536)
                if not chunk:
                    break
                tail.feed(chunk)
                kept = capture.feed(chunk)
                if kept:
                    sink.append(kept)
        except (OSError, ValueError):
            pass
        finally:
            try:
                stream.close()
            except OSError:
                pass

    thread = threading.Thread(target=run, daemon=True)
    thread.start()
    return thread


def _start_time(pid):
    """The process start time from /proc (Linux), or None when it cannot be read."""
    try:
        with open(f"/proc/{pid}/stat", "rb") as handle:
            fields = handle.read().rsplit(b")", 1)[1].split()
    except (OSError, IndexError):
        return None
    return fields[19] if len(fields) > 19 else None  # field 22 of stat; fields[0] is field 3


def _group_is_ours(proc):
    """Whether the process group named by the adapter's pid still belongs to this task.

    Until the leader is reaped its pid, and so the group id, cannot be reused. Afterwards the
    id stays reserved only while group members remain; once it is free another process may
    take it. On Linux the leader's start time, recorded at spawn, tells the two apart: a process
    now holding that pid with a different start time is foreign. Elsewhere there is no way to
    check, so a reaped leader's group is never signalled.
    """
    if proc.returncode is None:
        return True
    recorded = getattr(proc, "relay_start_time", None)
    if recorded is None:
        return False
    current = _start_time(proc.pid)
    # No process with that pid: the id is either free (the signal fails with ESRCH) or still
    # held by our surviving group members.
    return current is None or current == recorded


def _signal(proc, force):
    try:
        if PROCESS_GROUPS:
            if not _group_is_ours(proc):
                return
            os.killpg(proc.pid, signal.SIGKILL if force else signal.SIGTERM)
        elif proc.poll() is None:
            proc.kill() if force else proc.terminate()
    except OSError:
        pass


def _terminate(proc):
    """SIGTERM the adapter's process group (or the process itself), then SIGKILL after 1 s.

    The group is signalled while the leader is unreaped. After it has been reaped the group is
    signalled only where the leader's identity can still be checked (see _group_is_ours), so
    descendants it left behind are stopped on Linux but not on other POSIX systems.
    """
    if not PROCESS_GROUPS and proc.poll() is not None:
        return
    _signal(proc, force=False)
    killer = threading.Timer(1.0, _signal, (proc, True))
    killer.daemon = True
    killer.start()


def _remaining(task):
    return max(0.0, task["_deadline"] - time.monotonic())


def _wait(proc, task):
    try:
        proc.wait(timeout=_remaining(task))
        return False
    except subprocess.TimeoutExpired:
        _terminate(proc)
        proc.wait()
        return True


def _join_all(threads, seconds):
    deadline = time.monotonic() + seconds
    for thread in threads:
        thread.join(max(0.0, deadline - time.monotonic()))
    return not any(thread.is_alive() for thread in threads)


def _timeout_error(task, output, error):
    """The timeout message plus the last bytes the agent printed on each stream.

    ``output`` and ``error`` are the bounded tails of the captured stdout and stderr, so their
    join can reach twice MAX_OUTPUT; the last MAX_OUTPUT bytes are kept, the same budget the
    other paths apply. An agent that printed nothing keeps the bare message.
    """
    message = f"Agent exceeded {task['timeoutMs']} ms"
    tail = "\n".join(part for part in (output, error) if part)
    if not tail:
        return message
    encoded = tail.encode("utf-8")
    if len(encoded) > MAX_OUTPUT:
        tail = encoded[-MAX_OUTPUT:].decode("utf-8", "replace")
    return f"{message}\n{tail}"


def _collect(proc, threads):
    """Wait a bounded time for the adapter's I/O threads once the adapter has exited.

    A descendant that still holds a pipe (for example one that called setsid(), or any child on
    Windows) could block a write or delay EOF forever. After a short grace the group is signalled
    once more and then the relay stops waiting: the daemon I/O threads are abandoned, whatever
    output was captured is used, and the task's slot is released.
    """
    if not _join_all(threads, COLLECT_GRACE_S):
        _terminate(proc)
        _join_all(threads, 1.5)


def _spawn(agent, task, argv, env, stdin):
    """Start an adapter process and register it with the task in one step.

    Returns None when the task was already cancelled, timed out, could not be sandboxed,
    or could not start. A process racing with cancellation is terminated after registration.
    """
    with LOCK:
        if task["status"] != "running":
            return None
    if task.get("_sandbox"):
        try:
            argv = _sandboxed(agent, task, argv)
        except GitUnknown as exc:
            if _remaining(task) > 0:  # without time left the deadline check below ends the task
                _finish(task, "failed", error=(
                    f"read_only_git_unknown: cannot protect the git metadata of {_task_cwd(agent, task)}, "
                    f"so the task did not start: {exc}. Fix git for this directory (the relay ignores the "
                    "global git configuration, so safe.directory there does not apply), "
                    "or submit without readOnly"))
                return None
    if _remaining(task) <= 0:  # git discovery may have used the task's time up
        _finish(task, "timed_out", error=f"Agent exceeded {task['timeoutMs']} ms")
        return None
    try:
        proc = subprocess.Popen(
            argv, cwd=_task_cwd(agent, task), env=env, stdin=stdin,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=PROCESS_GROUPS,
        )
    except OSError as exc:
        detail = exc.strerror or str(exc)
        # Only path/execute-related failures get the new guidance. Preserve
        # the legacy error text for unrelated failures such as resource limits.
        if exc.errno in (errno.ENOENT, errno.ENOTDIR, errno.EACCES, errno.ENOEXEC):
            detail = (f"worker_start_failed: {detail}. "
                      "Check the worker executable, working directory and effective PATH.")
        _finish(task, "failed", error=detail)
        return None
    proc.relay_start_time = _start_time(proc.pid)
    with LOCK:
        task["_proc"] = proc
        cancelled = task["status"] != "running"
    if cancelled:
        _terminate(proc)
    return proc


def _feed(proc, data):
    """Write the request to stdin on a thread so a non-reading adapter cannot block the deadline."""
    result = {}

    def run():
        try:
            proc.stdin.write(data)
            proc.stdin.close()
        except (OSError, ValueError) as exc:
            result["error"] = getattr(exc, "strerror", None) or str(exc)

    thread = threading.Thread(target=run, daemon=True)
    thread.start()
    return thread, result


def _timed_out(exc, started, task):
    if isinstance(exc, (socket.timeout, TimeoutError)):
        return True
    if isinstance(getattr(exc, "reason", None), (socket.timeout, TimeoutError)):
        return True
    return (time.monotonic() - started) * 1000 >= task["timeoutMs"]


def _task_cwd(agent, task):
    return task.get("cwd") or agent.get("cwd")


def _sandbox_available():
    return sys.platform == "darwin" and os.access(SANDBOX_EXEC, os.X_OK)


class GitUnknown(Exception):
    """git could not say where a repository's git metadata is, so the relay cannot protect it."""


def _looks_like_git_dir(path):
    """True when ``path`` has what git itself asks of a git directory: a HEAD, an objects/ and a refs/."""
    head = os.path.join(path, "HEAD")
    return ((os.path.isfile(head) or os.path.islink(head))
            and os.path.isdir(os.path.join(path, "objects")) and os.path.isdir(os.path.join(path, "refs")))


def _git_entry(directory):
    """The nearest sign of a repository at or above ``directory``, or None when there is none.

    A sign is a ``.git`` entry (file or directory), or a directory that is itself a git directory, as
    a bare repository is: git finds it from any directory inside it, and it has no ``.git``.
    """
    for candidate in (Path(directory), *Path(directory).parents):
        if os.path.lexists(candidate / ".git"):
            return str(candidate / ".git")
        if _looks_like_git_dir(candidate):
            return str(candidate)
    return None


def _git_path(cwd, arg, deadline=None):
    """What ``git rev-parse arg`` prints for ``cwd`` as an absolute path; raises GitUnknown on any failure.

    Failures are: git missing, slower than GIT_TIMEOUT_S or than the time left before ``deadline`` (a
    time.monotonic() value), a non-zero exit (not a repository, unsafe owner), and output that is not an
    existing directory (an old git echoes an option it does not know). It runs outside the sandbox, so
    it is the relay's trusted git by absolute path, in the minimal environment of _git_env: a git a
    task planted on PATH, or a ~/.gitconfig it wrote, must not run or apply. The path is read as bytes:
    it ends in git's one newline and may contain others. A relative path is relative to ``cwd``.
    """
    timeout = GIT_TIMEOUT_S if deadline is None else min(GIT_TIMEOUT_S, deadline - time.monotonic())
    if timeout <= 0:
        raise GitUnknown("the task's time ran out first")
    if TRUSTED_GIT is None:
        raise GitUnknown("the relay has no trusted git (it never searches PATH); "
                         "set AGENT_RELAY_GIT to an absolute path in the relay's environment")
    try:
        done = subprocess.run([TRUSTED_GIT, "-C", cwd, "rev-parse", arg], env=_git_env(),
                              stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              timeout=timeout)
    except subprocess.TimeoutExpired:
        raise GitUnknown(f"git rev-parse {arg} took longer than {timeout:.1f} s") from None
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        raise GitUnknown(f"git rev-parse {arg} could not run: {exc}") from None
    if done.returncode != 0:
        said = done.stderr.decode("utf-8", "replace").strip()[:200] or "no message"
        raise GitUnknown(f"git rev-parse {arg} exited {done.returncode}: {said}")
    printed = done.stdout[:-1] if done.stdout.endswith(b"\n") else done.stdout
    path = os.path.join(cwd, os.fsdecode(printed))
    if not printed or not os.path.isdir(path):
        raise GitUnknown(f"git rev-parse {arg} printed {path!r}, which is not a directory")
    return path


def _git_metadata(cwd, deadline=None):
    """The real paths of the git directory and the shared git directory of the repository around ``cwd``.

    A linked worktree keeps its index, HEAD and reflog under the main repository's
    .git/worktrees/<name>, and its refs, objects and config in the main repository's .git. The same
    holds for a repository whose .git is a file and for a cwd below the top of a checkout. None of
    these is under the cwd, so a deny on the cwd alone would let a read-only agent rewrite them (for
    example ``git --work-tree=/tmp/x checkout <rev> -- <path>`` rewrites the real worktree's index).

    Fails closed. With no sign of a repository at or above the cwd (a ``.git`` entry, or a directory
    that looks like a git directory, as a bare repository does) the cwd is outside any repository, git
    is not asked, and the result is []. With one, git must answer: any failure raises GitUnknown,
    because a read-only task must not run with less protection than it promises. A directory that only
    looks like a git directory, and that git does not accept, is therefore refused too.
    """
    real = os.path.realpath(cwd)
    entry = _git_entry(real)
    if entry is None:
        return []
    try:
        paths = [_git_path(real, arg, deadline) for arg in ("--absolute-git-dir", "--git-common-dir")]
    except GitUnknown as exc:
        raise GitUnknown(f"{exc} (git metadata was expected at {entry})") from None
    return list(dict.fromkeys(os.path.realpath(path) for path in paths))


def _above(path):
    """Every directory above ``path``, up to but not including "/"."""
    return [str(parent) for parent in Path(path).parents][:-1]


def _owner_token_in_environment():
    """Whether the relay process itself carries an owner token in its environment."""
    return any((os.environ.get(name) or "").strip() for name in TOKEN_ENV)


def _sandboxed(agent, task, argv):
    """Wrap ``argv`` in a macOS sandbox that stops the process changing the tree it is reviewing.

    It cannot write under the task's cwd, the agent's allowedRoots, or the git metadata of the cwd
    (the git directory and the shared one, which for a worktree live outside the cwd). Reading them
    stays allowed, so git log, diff and show work. Everything else stays allowed, so the agent can
    still write its own state elsewhere and reach its model API. It cannot rename or delete a
    directory above any of these trees (or above the token file) either: moving /tmp/review away
    would let it write through the new path, which the deny on /tmp/review/tree no longer matches.
    Writes beside a protected tree, inside such a directory, stay allowed. The process runs as
    the relay's user, so one more rule stops it asking the relay to write for it, outside the
    sandbox: it cannot read the relay's token file (or move it, or a directory above it, to a path
    the read rule does not name). A non-team task also cannot connect to the relay's TCP port on
    any address; a team task with a communicable participant capability may reach that port so it
    can use team messages, its inbox, and acknowledgment, while every file and git write deny
    stays. Paths and the port go in as -D parameters, never as profile text, so a value cannot
    change the profile. The profile matches real paths, so each path is resolved first. Raises
    GitUnknown when the cwd is in a repository whose git metadata cannot be found (see
    _git_metadata).
    """
    cwd = _task_cwd(agent, task)
    protected = list(dict.fromkeys(os.path.realpath(path) for path in
                                   [cwd, *(agent.get("allowedRoots") or []),
                                    *_git_metadata(cwd, task.get("_deadline"))]))
    token = os.path.realpath(token_path())
    above = list(dict.fromkeys(parent for path in [token, *protected] for parent in _above(path)))
    params = {"TOKEN": token, "RELAY_PORT": str(PORT)}
    params.update((f"P{index}", path) for index, path in enumerate(protected))
    params.update((f"A{index}", path) for index, path in enumerate(above))
    trees = " ".join(f'(subpath (param "P{index}"))' for index in range(len(protected)))
    profile = (
        "(version 1)(allow default)"
        f"(deny file-write* {trees})"
        '(deny file-read* file-write* (literal (param "TOKEN")))'
    )
    team_channel = (bool(task.get("_team_token"))
                    and task.get("_team_communication", "poll") != "none"
                    and not _owner_token_in_environment())
    if not team_channel:
        profile += '(deny network-outbound (remote tcp (string-append "*:" (param "RELAY_PORT"))))'
    if task.get("_doorway_auto"):
        # Extend the native tree protections to the private inbox and common key directories.
        private = [task["_doorway_state"], Path.home() / ".ssh", Path.home() / ".aws"]
        for index, directory in enumerate(private):
            path = os.path.realpath(directory)
            params[f"D{index}"] = path
            profile += f'(deny file-read* file-write* (subpath (param "D{index}")))'
            for parent in _above(path):
                if parent not in above:
                    params[f"A{len(above)}"] = parent
                    above.append(parent)
    if above:  # a filter-less deny would block every unlink and rename
        parents = " ".join(f'(literal (param "A{index}"))' for index in range(len(above)))
        profile += f"(deny file-write-unlink {parents})"
    defines = [flag for name, value in params.items() for flag in ("-D", f"{name}={value}")]
    return [SANDBOX_EXEC, *defines, "-p", profile, *argv]


def _agent_argv(agent, task):
    """The command line without the task input: the agent's args, then the args its options map to."""
    return [agent["command"], *agent["args"], *task["_extra_args"]]


def active_role(agent):
    """The role in force for ``agent``, or None. It was resolved when the registry was loaded."""
    return agent.get("_role")


_ROLE_UNSET = object()


def _task_role(agent, task):
    """The role in force for one task, including a team dispatch override."""
    if task is not None and "_team_role" in task:
        return task["_team_role"]
    return active_role(agent)


def _composed_input(agent, text, role=_ROLE_UNSET, precomposed=False):
    """The task text as the agent receives it: the role's instructions, then the caller's input.

    A ``delivery: adapter`` role travels as its own field instead, so nothing is composed here.
    A team dispatch composes its participant role itself, so ``precomposed`` leaves the text alone.
    """
    if role is _ROLE_UNSET:
        role = active_role(agent)
    if precomposed or role is None or role["delivery"] != "prepend":
        return text
    header = f"{role['inputHeader']}\n\n" if role.get("inputHeader") else ""
    return f"{role['instructions']}\n\n{header}{text}"


def _role_overflow(agent, task_input, role=_ROLE_UNSET, precomposed=False):
    """Why a command agent's composed input does not fit on its command line, or None.

    The instructions and the caller's input share the last argument, so they share its budget. This
    runs at submission and again at dispatch, where a reload may have made the instructions longer.
    """
    if role is _ROLE_UNSET:
        role = active_role(agent)
    if agent["type"] != "command" or role is None:
        return None
    prompt_size = len(_composed_input(agent, "", role, precomposed).encode("utf-8"))
    size = len(_composed_input(agent, task_input, role, precomposed).encode("utf-8"))
    if size <= MAX_COMMAND_INPUT:
        return None
    return ("role_input_too_large",
            f"agent {agent['id']} carries role {role['id']} and takes its input on its "
            f"command line: {prompt_size} bytes of instructions plus this input need {size} bytes, "
            f"over AGENT_RELAY_MAX_COMMAND_INPUT_BYTES ({MAX_COMMAND_INPUT})")


def _role_sha(agent, role=_ROLE_UNSET):
    """The first 12 hex characters of the instructions in force, so a caller can tell them apart."""
    if role is _ROLE_UNSET:
        role = active_role(agent)
    return hashlib.sha256(role["instructions"].encode("utf-8")).hexdigest()[:12] if role else None


def _run_command(agent, task):
    env = task_environment(agent, task)
    env["A2A_TASK_ID"] = task["id"]
    env["A2A_SESSION_ID"] = task["sessionId"]
    prompt = _composed_input(agent, task["input"], _task_role(agent, task),
                             bool(task.get("_team_role_precomposed")))
    proc = _spawn(agent, task, [*_agent_argv(agent, task), prompt], env, subprocess.DEVNULL)
    if proc is None:
        return
    capture = _Capture(MAX_OUTPUT)
    out, err = [], []
    out_tail, err_tail = _Tail(MAX_OUTPUT), _Tail(MAX_OUTPUT)
    readers = (_pump(proc.stdout, out, capture, out_tail),
               _pump(proc.stderr, err, capture, err_tail))
    timed_out = _wait(proc, task)
    _collect(proc, readers)
    output = b"".join(out).decode("utf-8", "replace").strip()
    error = b"".join(err).decode("utf-8", "replace").strip()
    if timed_out:
        _finish(task, "timed_out", error=_timeout_error(task, out_tail.text(), err_tail.text()),
                output=output or None, outputTruncated=capture.truncated)
    elif proc.returncode == 0:
        _finish(task, "completed", output=output, outputTruncated=capture.truncated)
    else:
        _finish(task, "failed", output=output,
                error=error or f"Agent exited with {proc.returncode}",
                outputTruncated=capture.truncated)


def _run_stdio(agent, task):
    env = task_environment(agent, task)
    proc = _spawn(agent, task, _agent_argv(agent, task), env, subprocess.PIPE)
    if proc is None:
        return
    capture = _Capture(MAX_OUTPUT)
    out, err = [], []
    out_tail, err_tail = _Tail(MAX_OUTPUT), _Tail(MAX_OUTPUT)
    readers = (_pump(proc.stdout, out, capture, out_tail),
               _pump(proc.stderr, err, capture, err_tail))
    writer, fed = _feed(proc, (json.dumps(adapter_request(task, agent)) + "\n").encode("utf-8"))
    timed_out = _wait(proc, task)
    _collect(proc, (writer, *readers))
    stdin_error = fed.get("error")
    stdout = b"".join(out).decode("utf-8", "replace")
    stderr = b"".join(err).decode("utf-8", "replace")
    if timed_out:
        _finish(task, "timed_out", error=_timeout_error(task, out_tail.text(), err_tail.text()),
                output=stdout.strip() or None, outputTruncated=capture.truncated)
        return
    if proc.returncode != 0:
        _finish(task, "failed", error=stderr.strip() or f"Adapter exited with {proc.returncode}",
                outputTruncated=capture.truncated)
        return
    if capture.truncated:
        _finish(task, "failed", error="Adapter response exceeded output limit", outputTruncated=True)
        return
    try:
        response = json.loads(stdout)
    except ValueError:
        _finish(task, "failed",
                error=f"Adapter stdin failed: {stdin_error}" if stdin_error else "Adapter returned invalid JSON")
        return
    if (not isinstance(response, dict) or response.get("protocolVersion") != ADAPTER_PROTOCOL
            or response.get("status") not in ("completed", "failed")):
        _finish(task, "failed", error="Adapter returned an invalid relay.adapter/v1 response")
        return
    if "output" in response and not isinstance(response["output"], str):
        _finish(task, "failed", error="Adapter response output must be a string")
        return
    if "error" in response and not isinstance(response["error"], str):
        _finish(task, "failed", error="Adapter response error must be a string")
        return
    if response["status"] == "failed" and not response.get("error"):
        _finish(task, "failed", error="Adapter reported failure without an error")
        return
    try:
        usage = _adapter_usage(response)
    except ValueError as exc:
        _finish(task, "failed", error=str(exc))
        return
    _finish(task, response["status"], output=response.get("output", ""), error=response.get("error"), _usage=usage)


class _NoRedirect(urlrequest.HTTPRedirectHandler):
    """Never follow adapter redirects: the prompt must only reach the configured URL."""

    def redirect_request(self, *args, **kwargs):
        return None


def _read_body(stream, task):
    """Read at most MAX_OUTPUT + 1 bytes, giving up at the task deadline.

    The socket timeout alone bounds each recv, so an adapter that drip-feeds bytes could
    otherwise hold the task (and its active slot) far past its timeout. The loop ends when
    read1 returns nothing (Content-Length consumed, chunked terminator, or EOF) or the
    response reports that it is closed.
    """
    # ``stream`` is an HTTPResponse, or an HTTPError wrapping one in ``fp``; the socket
    # timeout must be set on the response that owns the connection.
    response = stream if isinstance(stream, http.client.HTTPResponse) else getattr(stream, "fp", None)
    if not isinstance(response, http.client.HTTPResponse):
        response = None
    read = response.read1 if response is not None else stream.read
    sock = getattr(getattr(getattr(response, "fp", None), "raw", None), "_sock", None)
    closed = response.isclosed if response is not None else (lambda: False)
    chunks, size = [], 0
    while size <= MAX_OUTPUT and not closed():
        remaining = _remaining(task)
        if remaining <= 0:
            raise TimeoutError(f"Agent exceeded {task['timeoutMs']} ms")
        if sock is not None:
            sock.settimeout(remaining)
        chunk = read(min(65536, MAX_OUTPUT + 1 - size))
        if not chunk:
            break
        chunks.append(chunk)
        size += len(chunk)
    return b"".join(chunks)


class _DeadlineFile:
    """The response's byte stream, ending every read at the task's deadline.

    ``opener.open``'s socket timeout bounds one recv, so an adapter that drips a header byte
    per interval resets it and the head is never complete. Re-arming the socket with what is
    left of the budget before each read -- as ``_read_body`` does for the body -- makes the
    head end at the deadline too. Bytes read while parsing the head stay buffered here so the
    body still starts where the socket left it.
    """

    def __init__(self, fp, sock, task):
        self._fp = fp
        self._sock = sock
        self._task = task
        self._buffer = b""

    def __getattr__(self, name):  # close, closed, fileno, ... stay the real stream's
        return getattr(self._fp, name)

    def _arm(self):
        remaining = _remaining(self._task)
        if remaining <= 0:
            raise TimeoutError(f"Agent exceeded {self._task['timeoutMs']} ms")
        self._sock.settimeout(remaining)

    def _take(self, size):
        take = len(self._buffer) if size < 0 else min(size, len(self._buffer))
        data, self._buffer = self._buffer[:take], self._buffer[take:]
        return data

    def readline(self, limit=-1):
        while True:
            end = self._buffer.find(b"\n") + 1
            if end:
                break
            if 0 < limit <= len(self._buffer):
                end = limit
                break
            self._arm()
            chunk = self._fp.read1(65536 if limit <= 0 else min(65536, limit - len(self._buffer)))
            if not chunk:  # EOF ends the line
                end = len(self._buffer)
                break
            self._buffer += chunk
        line, self._buffer = self._buffer[:end], self._buffer[end:]
        return line

    def read(self, size=-1):
        head = self._take(size)
        if size >= 0 and len(head) == size:
            return head
        self._arm()
        return head + (self._fp.read() if size < 0 else self._fp.read(size - len(head)))

    def read1(self, size=-1):
        if self._buffer:
            return self._take(size)
        self._arm()
        return self._fp.read1(size)


class _DeadlineResponse(http.client.HTTPResponse):
    """An HTTP response whose head and body reads give up at the task's deadline."""

    task = None  # bound per request by ``_deadline_connection``

    def __init__(self, sock, *args, **kwargs):
        super().__init__(sock, *args, **kwargs)
        self.fp = _DeadlineFile(self.fp, sock, self.task)


def _deadline_connection(base, task):
    """The urllib connection class whose responses read under ``task``'s deadline."""
    response = type("_DeadlineResponse", (_DeadlineResponse,), {"task": task})
    return type(f"_Deadline{base.__name__}", (base,), {"response_class": response})


class _DeadlineHTTPHandler(urlrequest.HTTPHandler):
    def __init__(self, task):
        super().__init__()
        self.task = task

    def http_open(self, req):
        return self.do_open(_deadline_connection(http.client.HTTPConnection, self.task), req)


class _DeadlineHTTPSHandler(urlrequest.HTTPSHandler):
    def __init__(self, task):
        super().__init__()
        self.task = task

    def https_open(self, req):
        return self.do_open(_deadline_connection(http.client.HTTPSConnection, self.task), req,
                            context=self._context)


def _run_http(agent, task):
    from urllib import error as urlerror

    opener = urlrequest.build_opener(_NoRedirect, _DeadlineHTTPHandler(task),
                                     _DeadlineHTTPSHandler(task))
    payload = json.dumps(adapter_request(task, agent)).encode("utf-8")
    request = urlrequest.Request(agent["url"], data=payload, method="POST",
                                 headers={"content-type": "application/json"})
    started = time.monotonic()
    try:
        with opener.open(request, timeout=max(_remaining(task), 0.001)) as response:
            content_type = (response.headers.get("content-type") or "").lower()
            raw = _read_body(response, task)
            code = response.status
            ok = 200 <= code < 300
    except urlerror.HTTPError as exc:
        if 300 <= exc.code < 400:
            location = exc.headers.get("location") if exc.headers else None
            _finish(task, "failed", error=f"HTTP adapter redirected ({exc.code} to {location}); "
                                          "redirects are not followed")
            exc.close()
            return
        content_type = ((exc.headers.get("content-type") if exc.headers else "") or "").lower()
        try:
            raw = _read_body(exc, task)
        except (OSError, socket.timeout) as read_error:
            _finish(task, "timed_out" if _remaining(task) <= 0 else "failed", error=str(read_error))
            return
        finally:
            exc.close()  # read1 never closes a fully read response; release the connection
        code = exc.code
        ok = False
    except (urlerror.URLError, socket.timeout, TimeoutError) as exc:
        status = "timed_out" if _timed_out(exc, started, task) else "failed"
        _finish(task, status, error=str(getattr(exc, "reason", exc)))
        return
    truncated = len(raw) > MAX_OUTPUT
    text = raw[:MAX_OUTPUT].decode("utf-8", "replace")
    is_json = "application/json" in content_type
    if truncated:
        if is_json:
            _finish(task, "failed", error="Adapter response exceeded output limit", outputTruncated=True)
        else:
            _finish(task, "completed" if ok else "failed", output=text,
                    error=None if ok else f"HTTP agent returned {code}", outputTruncated=True)
        return
    if not is_json:
        _finish(task, "completed" if ok else "failed", output=text,
                error=None if ok else f"HTTP agent returned {code}")
        return
    try:
        value = json.loads(text)
    except ValueError:
        _finish(task, "failed", error="HTTP adapter returned invalid JSON")
        return
    if (not isinstance(value, dict) or value.get("protocolVersion") != ADAPTER_PROTOCOL
            or value.get("status") not in ("completed", "failed")):
        _finish(task, "failed", error="HTTP adapter returned an invalid relay.adapter/v1 response")
        return
    if "output" in value and not isinstance(value["output"], str):
        _finish(task, "failed", error="Adapter response output must be a string")
        return
    if "error" in value and not isinstance(value["error"], str):
        _finish(task, "failed", error="Adapter response error must be a string")
        return
    if value["status"] == "failed" and not value.get("error"):
        _finish(task, "failed", error="Adapter reported failure without an error")
        return
    try:
        usage = _adapter_usage(value)
    except ValueError as exc:
        _finish(task, "failed", error=str(exc))
        return
    if not ok:
        _finish(task, "failed", error=value.get("error") or f"HTTP agent returned {code}",
                output=value.get("output", ""), _usage=usage)
        return
    _finish(task, value["status"], output=value.get("output", ""), error=value.get("error"), _usage=usage)


def _worker(agent, task):
    # _drain stamped the deadline while it held LOCK and before this thread existed: every write
    # to a live task dict happens under LOCK, because a poll may be rendering it (see visible).
    try:
        kind = agent["type"]
        if kind in ("command", "stdio"):
            launch = _worker_launchability(agent, _task_cwd(agent, task))
            if _remaining(task) <= 0:
                _finish(task, "timed_out", error=f"Agent exceeded {task['timeoutMs']} ms")
                return
            if launch["status"] == "blocked":
                _finish(task, "failed", error=(
                    f"worker_start_failed: {launch['reason']}. "
                    "Check the worker executable, working directory and effective PATH."))
                return
        if kind == "command":
            _run_command(agent, task)
        elif kind == "stdio":
            _run_stdio(agent, task)
        else:
            _run_http(agent, task)
    except Exception as exc:  # noqa: BLE001 - surface any adapter failure on the task
        _finish(task, "failed", error=str(exc))
    finally:
        _release(task)


def _forget_worker_token(task):
    token = task.pop("_worker_token", None)
    if token:
        WORKER_CREDENTIALS.pop(hashlib.sha256(token.encode()).hexdigest(), None)


def _worker_live(task_id):
    task = TASKS.get(task_id)
    return bool(task and task.get("status") == "running" and task.get("_worker_token"))


def _finish(task, status, **fields):
    with LOCK:
        if task["status"] not in ("queued", "running"):
            return
        _forget_worker_token(task)
        task["status"] = status
        task["finishedAt"] = now_iso()
        task["_finished"] = time.monotonic()
        task.update({key: value for key, value in fields.items() if value is not None})
        _remove_team_mcp_config(task)
        _record_history_transition(task)
        TASK_CONDITION.notify_all()


def _release(task):
    """Free the task's active slot once its worker, and so its adapter process, is done.

    A cancelled task keeps its slot until the process exits (or the HTTP request returns), so
    the relay never runs more than MAX_ACTIVE adapters at once.
    """
    global ACTIVE
    with LOCK:
        _forget_worker_token(task)
        task.pop("_proc", None)
        if task.get("status") not in ("queued", "running"):
            _remove_team_mcp_config(task)
        if task.pop("_counted", False):
            ACTIVE -= 1
    _drain()


def _drain():
    global ACTIVE
    with LOCK:
        explicit_active = _env("AGENT_RELAY_MAX_ACTIVE", "A2A_RELAY_MAX_ACTIVE") is not None
        running_limit = min(
            (t["_policy"]["concurrency"] if t.get("_policy") else MAX_ACTIVE
             for t in TASKS.values() if t.get("_counted")), default=float("inf"))
        if explicit_active:
            running_limit = min(running_limit, MAX_ACTIVE)
        while QUEUE:
            task = QUEUE[0]
            if task["status"] != "queued":
                QUEUE.pop(0)
                continue
            task_limit = task["_policy"]["concurrency"] if task.get("_policy") else MAX_ACTIVE
            if ACTIVE >= min(running_limit, task_limit):
                break
            QUEUE.pop(0)
            agent = AGENTS.get(task["agentId"])
            if agent is None:
                task["status"] = "failed"
                task["finishedAt"] = now_iso()
                task["_finished"] = time.monotonic()
                task["error"] = "unknown_agent"
                _record_history_transition(task)
                TASK_CONDITION.notify_all()
                continue
            if task.get("_doorway_pin"):
                try:
                    identity = native_worker.executable_identity(agent)
                    current_pin = native_worker.registry_pin(agent, task.get("cwd"), identity=identity)
                except (OSError, ValueError):
                    current_pin = None
                if current_pin is None or not hmac.compare_digest(
                        current_pin, task["_doorway_pin"]):
                    _finish(task, "failed", error="doorway_policy_mismatch: registry changed while queued")
                    continue
                # Launch by the resolved absolute path whose identity the pin covered.
                agent = dict(agent, command=identity["path"])
            extra_args, sandbox, error = _dispatch_plan(agent, task)
            if error:
                if error[0] in ("team_communication_changed", "team_owner_token_exposed") and task.get("_team_token"):
                    _forget_team_token(task["_team_token"])
                _finish(task, "failed", error=f"{error[0]}: {error[1]}")
                continue
            task["_extra_args"], task["_sandbox"] = extra_args, sandbox
            # The record names what runs: a reload may have replaced the instructions since submission.
            role = _task_role(agent, task)
            if role is not None:
                task["role"], task["rolePromptSha256"] = role["id"], _role_sha(agent, role)
            ACTIVE += 1
            running_limit = min(running_limit, task_limit)
            task["_counted"] = True
            task["_adapter"] = agent["type"]
            task["status"] = "running"
            if (agent["type"] in ("command", "stdio") and not sandbox
                    and not task.get("readOnly") and "_team_communication" not in task
                    and "_team_role" not in task and not task.get("_team_id")
                    and not task.get("_doorway_pin")):
                token = secrets.token_urlsafe(32)
                task["_worker_token"] = token
                WORKER_CREDENTIALS[hashlib.sha256(token.encode()).hexdigest()] = task["id"]
            task["startedAt"] = now_iso()
            _record_history_transition(task)
            # One deadline covers process startup, request delivery, execution, and reading an HTTP
            # adapter's response; a spawned adapter's output is collected under a short post-exit
            # grace. Stamped here, under LOCK, and before the thread exists: a worker that added it
            # after starting would be writing a dict that a poll may be rendering (see visible).
            task["_deadline"] = time.monotonic() + task["timeoutMs"] / 1000.0
            threading.Thread(target=_worker, args=(agent, task), daemon=True).start()


def _forget(task):
    _remove_team_mcp_config(task)
    del TASKS[task["id"]]
    request_key = task.get("_request_key")
    if request_key:
        REQUEST_IDS.pop(request_key, None)
    TASK_CONDITION.notify_all()


def _purge_expired():
    """Drop terminal tasks that finished more than TASK_RETENTION_MS ago. Call with LOCK held."""
    if not TASK_RETENTION_MS:
        return
    cutoff = time.monotonic() - TASK_RETENTION_MS / 1000.0
    for task in [task for task in TASKS.values() if task.get("_finished", cutoff + 1) <= cutoff]:
        _forget(task)


def _purge_periodically():
    """Enforce retention on an idle relay too, not only when a request arrives."""
    interval = min(TASK_RETENTION_MS / 1000.0, 60.0)
    while True:
        time.sleep(interval)
        with LOCK:
            _purge_expired()



def _pressure_guard():
    """Stop active runs once critical pressure has held for the whole hold time.

    An idle relay never probes: with nothing running there is nothing to lose, and the streak
    restarts with the next run instead of carrying its age across a quiet gap.
    """
    hold = pressure.CriticalHold(PRESSURE_HOLD_MS)
    while not SHUTTING_DOWN:
        time.sleep(PRESSURE_INTERVAL_MS / 1000.0)
        try:
            if not WORKFLOW_ENGINE.active_ids():
                hold.reset()
                continue
            hold.sample(pressure.snapshot())
            if not hold.should_stop():
                continue
            killed = WORKFLOW_ENGINE.kill_all(hold.message())
            hold.reset()
            if killed:
                _log(f"device pressure critical: stopped {len(killed)} workflow run(s) "
                     f"({', '.join(killed)}); resume them when the machine recovers")
        except Exception as exc:  # noqa: BLE001 - the guard must never take the relay down
            _log(f"pressure guard error: {exc}", err=True)


def _make_room():
    """Evict the task that finished longest ago, so a long run's result survives its own arrival.

    Every terminal task records ``_finished`` when it leaves queued/running, and that monotonic
    stamp — not insertion order, which is creation order — decides the victim. A terminal record
    without the stamp is not produced by any path here; such a record is not evictable rather
    than ranked by a guessed time.
    """
    if len(TASKS) < MAX_TASKS:
        return True
    finished = [task for task in TASKS.values()
                if task["status"] not in ("queued", "running") and "_finished" in task]
    if not finished:
        return False
    _forget(min(finished, key=lambda task: task["_finished"]))
    return True


def _terminate_task(task):
    proc = task.get("_proc")
    if proc is not None:
        _terminate(proc)


def _cancellation_mode(agent_type):
    return "request_only" if agent_type == "http" else "process_signal"


def _valid(value, limit=128):
    return isinstance(value, str) and 0 < len(value) <= limit


def _encodable(text):
    """True when ``text`` survives a UTF-8 encode.

    ``json.loads`` accepts an escape such as ``"\\ud800"`` and hands back a lone surrogate.
    Encoding that for the input size check raises ``UnicodeEncodeError``, which would surface as
    a 500, so the input check refuses it as malformed input first. Paths use ``os.fsencode``
    separately, because the filesystem codec accepts the ``surrogateescape`` form of a real
    non-UTF-8 name.
    """
    try:
        text.encode("utf-8")
    except UnicodeEncodeError:
        return False
    return True


def _is_positive_int(value):
    return isinstance(value, int) and not isinstance(value, bool) and value > 0


def _within(root, candidate):
    try:
        return os.path.commonpath([root, candidate]) == root
    except ValueError:
        return False


def _team_source_allowed(agent, source):
    """Whether the agent's configured roots contain the recorded source repository."""
    roots = [os.path.realpath(root) for root in (agent.get("allowedRoots") or [])
             if isinstance(root, str)]
    if agent.get("cwd"):
        roots.append(os.path.realpath(agent["cwd"]))
    return any(_within(root, os.path.realpath(source)) for root in roots)


def _has_path_syntax(value):
    """Is this a nonempty filesystem path without doing any filesystem I/O?"""
    if not isinstance(value, str) or not value or "\0" in value:
        return False
    try:
        os.fsencode(value)
    except UnicodeEncodeError:
        return False
    return True


def _resolve_task_cwd(agent, requested):
    """Return (cwd, error). A None cwd means the agent's default applies."""
    if requested is None:
        return None, None
    if not isinstance(requested, str) or not requested:
        return None, "invalid_cwd"
    # Keep the request-specific error; the shared check accepts surrogateescape
    # representations of real non-UTF-8 paths and performs no filesystem work.
    if not _has_path_syntax(requested):
        return None, "malformed_cwd"
    candidate = os.path.realpath(requested)
    roots = list(agent.get("allowedRoots") or [])
    if agent.get("cwd"):
        roots.append(agent["cwd"])
    if not any(_within(os.path.realpath(root), candidate) for root in roots):
        return None, "cwd_not_allowed"
    if not os.path.isdir(candidate):
        return None, "invalid_cwd"
    return candidate, None


def _resolve_options(agent, requested):
    """Return (options, args, error) for the options a task asks for.

    ``options`` is the request normalised (None when empty) and ``args`` the fixed arguments the
    registry maps it to, in the registry's order. Only registry text reaches the command line:
    a caller's value selects an entry and is never passed on. ``error`` is an (error, message)
    pair for a 400 response.
    """
    if requested is None or requested == {}:
        return None, [], None
    if not isinstance(requested, dict) or not all(
            isinstance(name, str) and name and isinstance(value, str)
            for name, value in requested.items()):
        return None, [], ("invalid_options",
                          "options must be an object of option names to value strings")
    declared = agent.get("options") or {}
    if not declared:
        return None, [], ("unknown_option", f"agent {agent['id']} declares no options")
    for name, value in requested.items():
        if name not in declared:
            return None, [], ("unknown_option", f"unknown option {name} for agent {agent['id']}; "
                                                f"allowed options: {', '.join(declared)}")
        if value not in declared[name]:
            return None, [], ("invalid_option_value",
                              f"option {name} does not allow {value!r}; "
                              f"allowed values: {', '.join(declared[name])}")
    args = [arg for name, values in declared.items() if name in requested
            for arg in values[requested[name]]]
    return dict(requested), args, None


def _read_only_refusal(agent):
    """Why this agent cannot take a read-only task on this host, or None when it can."""
    profile = agent.get("readOnly")
    if profile is None:
        return (f"agent {agent['id']} has no readOnly profile, so it cannot promise a read-only run "
                "(GET /v1/agents shows which agents support readOnly)")
    if profile.get("sandbox") and not _sandbox_available():
        return (f"agent {agent['id']} runs read-only tasks under sandbox-exec, "
                "which is available on macOS only")
    return None


def _cwd_required(agent, task_cwd):
    """Why a sandboxed read-only task has no tree to protect, or None. ``agent`` has a readOnly profile."""
    if agent["readOnly"].get("sandbox") and not (task_cwd or agent.get("cwd")):
        return (f"agent {agent['id']} runs read-only tasks in a sandbox that protects the task's cwd; "
                "pass cwd, or set cwd on the agent")
    return None


def _input_refusal(agent, task_input):
    """Why a read-only task's input may not go on the command line as it is, or None.

    ``agent`` has a readOnly profile. A command agent gets the text as its last argument, after the
    profile's args and with nothing between them, so a prepending role already puts its instructions
    in front of the caller's words and this check sees that. An input that starts with "-" is then an
    option, and with most parsers the last one wins: "--access=write" would undo "--access=read". So the profile must say how the input is separated: with an ``inputSeparator``
    (for example "--") the relay puts it before the input and any input is data; without one, an
    input that starts with "-" is refused. A stdio agent gets its input on stdin, so nothing is
    refused. A profile without args has no argument for the input to override: the sandbox is its
    contract.
    """
    profile = agent["readOnly"]
    if (agent["type"] != "command" or not profile.get("args") or profile.get("inputSeparator")
            or not task_input.startswith("-")):
        return None
    return (f"agent {agent['id']} takes its input as a command-line argument, and an input that starts with "
            "\"-\" could be read as an option that overrides its read-only arguments: start the input with "
            "another character, or ask the owner to set inputSeparator (for example \"--\") in the agent's "
            "readOnly profile")


def _dispatch_plan(agent, task):
    """Re-check a queued task against the registry entry that is about to run it.

    Returns (extra_args, sandbox, error). The registry may have been reloaded since the task was
    accepted, so what was valid then proves nothing now: the task's options must still resolve, and a
    read-only task needs an entry that still promises it on this host and still lets its input onto the
    command line. A team task must retain its admitted channel availability; poll and push share the
    channel, but none does not. A queued read-only team task is also checked against the owner-token
    guard if its current config uses the sandbox. ``error`` is the (code, message) explaining why a
    task must not start. The extra args and sandbox flag come from the current entry.
    """
    pinned_communication = task.get("_team_communication")
    current_communication = _agent_communication(agent)
    # Poll and push declarations share this version's scoped MCP inbox and process wakes.
    # Only a change in channel availability invalidates the queued team's admission.
    if (pinned_communication is not None
            and (pinned_communication == "none") != (current_communication == "none")):
        return None, False, ("team_communication_changed",
                             "the worker team channel was enabled or disabled after admission; "
                             "review its configuration and submit a new request")
    if pinned_communication is not None and task.get("readOnly"):
        refusal = _team_read_only_communication_refusal(agent, pinned_communication)
        if refusal:
            return None, False, ("team_owner_token_exposed", refusal)
    _, option_args, error = _resolve_options(agent, task.get("options"))
    if error:
        return None, False, error
    # A task accepted under a role must not run silently without its instructions, and the role's
    # instructions were reloaded with this entry, so they may now be longer than the input was
    # accepted against.
    role = _task_role(agent, task)
    if "_team_role" not in task and task.get("role") and role is None:
        return None, False, ("role_removed",
                             f"agent {agent['id']} carried role {task['role']} when this task was "
                             "accepted and no longer does, so it would run without that role's "
                             "instructions: restore the role and reload, or submit the task again")
    if agent["type"] == "command":
        overflow = _role_overflow(agent, task["input"], role,
                                  bool(task.get("_team_role_precomposed")))
        if overflow:
            return None, False, overflow
    if not task.get("readOnly"):
        return option_args, False, None
    refusal = _read_only_refusal(agent)
    if refusal:
        return None, False, ("read_only_unsupported", refusal)
    refusal = _cwd_required(agent, task.get("cwd"))
    if refusal:
        return None, False, ("cwd_required", refusal)
    refusal = _input_refusal(agent, _composed_input(agent, task["input"]))
    if refusal:
        return None, False, ("invalid_input", refusal)
    profile = agent["readOnly"]
    # The profile's args go last, so no option's args can follow and override them, then the separator
    # that keeps the input (appended after these) from being read as an option.
    separator = [profile["inputSeparator"]] if profile.get("inputSeparator") else []
    return option_args + profile.get("args", []) + separator, bool(profile.get("sandbox")), None


def _limits():
    return {
        "timeoutMs": TIMEOUT_MS,
        "maxTimeoutMs": MAX_TIMEOUT_MS or None,
        "maxWaitMs": MAX_WAIT_MS,
        "maxBodyBytes": MAX_BODY,
        "maxCommandInputBytes": MAX_COMMAND_INPUT,
        "maxRolePromptBytes": MAX_ROLE_PROMPT,
        "maxOutputBytes": MAX_OUTPUT,
        "maxTasks": MAX_TASKS,
        "taskRetentionMs": TASK_RETENTION_MS or None,
        "maxActive": MAX_ACTIVE,
        "maxSteps": MAX_STEPS,
        "maxWorkflows": MAX_WORKFLOWS,
        "maxForEach": MAX_FOREACH,
        "maxDelegationDepth": MAX_DELEGATION_DEPTH,
        "maxDelegatedTasks": MAX_DELEGATED_TASKS,
    }


LAUNCH_BLOCKERS = {
    "invalid_worker_cwd": "Worker directory setting is empty or malformed; check the registry.",
    "worker_cwd_unavailable": "Worker directory is missing or inaccessible.",
    "invalid_worker_command": "Worker command is empty or malformed; check the registry.",
    "worker_command_unavailable": "Worker command is not executable in its effective cwd and PATH.",
}


def _blocked_worker(reason):
    return {"status": "blocked", "reason": reason, "message": LAUNCH_BLOCKERS[reason]}


def _worker_config_blocker(agent, task_cwd=None):
    """Detect invalid process arguments without inspecting the filesystem."""
    if agent["type"] not in ("command", "stdio"):
        return None
    if not _has_path_syntax(agent["command"]):
        return "invalid_worker_command"
    cwd = task_cwd or agent.get("cwd")
    if cwd is not None and not _has_path_syntax(cwd):
        return "invalid_worker_cwd"
    return None


def _worker_launchability(agent, task_cwd=None):
    """Check the effective local invocation. Never call this with the relay lock held."""
    if agent["type"] == "http":
        return {"status": "unverified", "reason": "http_not_probed"}
    blocker = _worker_config_blocker(agent, task_cwd)
    if blocker:
        return _blocked_worker(blocker)
    # Windows Popen resolves executables differently; don't guess at its search.
    if os.name != "posix":
        return {"status": "unverified", "reason": "platform_not_checked"}

    cwd = task_cwd or agent.get("cwd")
    command = agent["command"]
    if cwd is None or not os.path.isabs(cwd):
        try:
            cwd = os.path.join(os.getcwd(), cwd or "")
        except OSError:
            return {"status": "unverified", "reason": "local_inspection_failed"}

    try:
        if not stat.S_ISDIR(os.stat(cwd).st_mode) or not os.access(cwd, os.X_OK):
            return _blocked_worker("worker_cwd_unavailable")
    except (FileNotFoundError, NotADirectoryError, PermissionError):
        return _blocked_worker("worker_cwd_unavailable")
    except OSError:
        return {"status": "unverified", "reason": "local_inspection_failed"}

    if "/" in command:
        candidates = (os.path.join(cwd, command),)
    else:
        # Popen searches the child environment's PATH. Empty and relative entries are
        # resolved from the child's cwd, not from the relay's own working directory.
        candidates = (os.path.join(cwd, directory, command)
                      for directory in os.get_exec_path(environment(agent)))
    uncertain = False
    for candidate in candidates:
        try:
            if stat.S_ISREG(os.stat(candidate).st_mode) and os.access(candidate, os.X_OK):
                return {"status": "launchable"}
        except (FileNotFoundError, NotADirectoryError, PermissionError):
            pass
        except (OSError, ValueError, UnicodeError):
            uncertain = True
    if uncertain:
        return {"status": "unverified", "reason": "local_inspection_failed"}
    return _blocked_worker("worker_command_unavailable")


def _agent_listing(tags=None):
    """The agents GET /v1/agents reports.

    ``tags`` (the names a ``?tag=`` query carried) keeps only the agents that declare every
    one of them, so an unknown tag is an empty list rather than an error. ``model`` and
    ``tags`` are discovery metadata: they appear only when the registry declares them.
    """
    listing = []
    for agent in AGENTS.values():
        if tags is not None and not set(tags) <= set(agent.get("tags") or ()):
            continue
        entry = {
            "id": agent["id"],
            "name": agent.get("name") or agent["id"],
            "adapter": agent["type"],
            "communication": _agent_communication(agent),
            "launchability": _worker_launchability(agent),
            "timeoutMs": agent.get("timeoutMs") or TIMEOUT_MS,
            "capabilities": {
                **agent["capabilities"],
                "cancellation": _cancellation_mode(agent["type"]),
            },
        }
        if agent.get("description") is not None:
            entry["description"] = agent["description"]
        if agent.get("model") is not None:
            entry["model"] = agent["model"]
        if agent.get("tags") is not None:
            entry["tags"] = list(agent["tags"])
        if agent.get("cwd") is not None:
            entry["cwd"] = agent["cwd"]
        if agent.get("allowedRoots") is not None:
            entry["allowedRoots"] = agent["allowedRoots"]
        if agent.get("delegateTo") is not None:
            entry["delegateTo"] = agent["delegateTo"]
        if agent.get("options"):
            entry["options"] = {name: list(values) for name, values in agent["options"].items()}
        agent_roles = agent.get("roles") or []
        if agent_roles:
            entry["roles"] = list(agent_roles)
            entry["role"] = agent_roles[0]
            entry["roleDescription"] = agent["_roles"][0]["description"]
        if _read_only_refusal(agent) is None:
            entry["readOnly"] = "supported"
            entry["readOnlySandboxed"] = bool(agent["readOnly"].get("sandbox"))
        else:
            entry["readOnly"] = "unsupported"
        listing.append(entry)
    return listing


def _policy_caps(policy):
    """Apply explicitly configured server ceilings to a preference policy."""
    policy = dict(policy)
    for key, limit, names in (
        ("concurrency", MAX_ACTIVE, ("AGENT_RELAY_MAX_ACTIVE", "A2A_RELAY_MAX_ACTIVE")),
        ("maxTasks", MAX_DELEGATED_TASKS, ("AGENT_RELAY_MAX_DELEGATED_TASKS", "A2A_RELAY_MAX_DELEGATED_TASKS")),
        ("maxDepth", MAX_DELEGATION_DEPTH, ("AGENT_RELAY_MAX_DELEGATION_DEPTH", "A2A_RELAY_MAX_DELEGATION_DEPTH")),
    ):
        if _env(*names) is not None:
            policy[key] = min(policy[key], limit)
    if MAX_TIMEOUT_MS:
        policy["timeoutMs"] = min(policy["timeoutMs"], MAX_TIMEOUT_MS)
    return policy


def _delegation_error(parent, agent, policy=None):
    """Return (status, error, message) when the parent task may not delegate to ``agent``."""
    parent_agent = AGENTS.get(parent["agentId"])
    if parent_agent is None:
        # Fail closed: without the parent's registry entry its delegateTo cannot be checked.
        return 403, "delegation_not_allowed", (
            f"agent {parent['agentId']} is no longer registered, so it may not delegate")
    allowed = parent_agent.get("delegateTo")
    if allowed is not None and agent["id"] not in allowed:
        return 403, "delegation_not_allowed", (
            f"agent {parent['agentId']} may not delegate to {agent['id']} (see its delegateTo in GET /v1/agents)")
    if agent["id"] in parent["_lineage"]:
        return 409, "delegation_cycle", (
            f"{agent['id']} is already in this delegation chain: {' > '.join(parent['_lineage'])}")
    if policy is not None:
        policy = _policy_caps(policy)
    depth_limit = MAX_DELEGATION_DEPTH if policy is None else policy["maxDepth"]
    task_limit = MAX_DELEGATED_TASKS if policy is None else policy["maxTasks"]
    if len(parent["_lineage"]) > depth_limit:
        return 409, "delegation_depth_exceeded", (
            f"delegation depth would exceed AGENT_RELAY_MAX_DELEGATION_DEPTH ({depth_limit})")
    if parent["_root"]["_delegated"] >= task_limit:
        return 429, "delegation_budget_exhausted", (
            f"this task tree already created AGENT_RELAY_MAX_DELEGATED_TASKS ({task_limit}) tasks")
    return None


def _list_tasks(session_id=None, status=None, limit=100, parent_id=None):
    # One lock hold covers the filter, the order and every render: the listing then describes the
    # tasks as they were at one instant, and no render walks a dict a writer is still updating
    # (every write to a live task dict holds LOCK — see visible and docs/decisions.md).
    with LOCK:
        tasks = [task for task in TASKS.values()
                 if (parent_id is None or task.get("parentTaskId") == parent_id)
                 and (session_id is None or task.get("sessionId") == session_id)
                 and (status is None or task["status"] == status)]
        tasks.sort(key=lambda task: task.get("createdAt") or "", reverse=True)
        result = [visible(task) for task in tasks[:limit]]
        for task in result:
            name = NAMED_SESSIONS.name(task.get("sessionId"))
            if name is not None:
                task["sessionName"] = name
        return result


def _session_task_snapshot():
    with LOCK:
        return [dict(task) for task in TASKS.values()]


def _is_valid_wait(value):
    return _is_positive_int(value) and value <= MAX_WAIT_MS


def _invalid_wait():
    return {"error": "invalid_wait",
            "message": (f"waitMs must be an integer from 1 to {MAX_WAIT_MS}; "
                        "GET /v1/tasks/:id?waitMs= waits on an existing task")}


def _wait_for_terminal(task_id, wait_ms):
    deadline = time.monotonic() + wait_ms / 1000.0
    with TASK_CONDITION:
        while True:
            task = TASKS.get(task_id)
            if task is None or task["status"] not in ("queued", "running"):
                return task
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return task
            TASK_CONDITION.wait(remaining)


def _drain_refusal():
    """The refusal a new external admission gets while a drain is held, or None.

    Exit/tick code must call this with LOCK held, so the close of the
    check-and-admit race is one decision: a replayed request is answered
    before this gate, so its semantics never change during a drain.
    """
    if DRAIN is None:
        return None
    return 503, {"error": "drain_active",
                 "message": "An update drain is held; new external task and workflow "
                            "admissions are refused until it is released"}


def _barrier_refusal():
    """The refusal every new external admission gets while the private update
    barrier of this installation holds admission closed, or None.

    The barrier survives a relay restart: it is read once at startup, before
    any work is served, so a mid-activation crash can never silently reopen
    admission and autostarted relays cannot admit work inside the gap.
    """
    if UPDATE_BARRIER is None:
        return None
    transaction = UPDATE_BARRIER.get("transactionId")
    name = " transaction %s" % transaction if transaction else ""
    return 503, {"error": "update_barrier_active",
                 "message": "An update activation%s holds admission closed: %s New "
                            "task and workflow admissions are refused until the "
                            "transaction is committed or aborted with recover-abort"
                            % (name, UPDATE_BARRIER.get("reason"))}


def _admission_refusal():
    """One admission gate: the live drain, then the persistent update barrier."""
    return _drain_refusal() or _barrier_refusal()


def _load_update_barrier():
    """Read this installation's private update state once, before serving work.

    Failing to read it is itself a refusal: unreadable, malformed, stale or
    foreign update state refuses every new admission until it is recovered.
    """
    global UPDATE_BARRIER
    running = REVISION["commit"] if update_transaction.COMMIT_RE.fullmatch(
        REVISION["commit"]) else None
    try:
        UPDATE_BARRIER = update_transaction.admission_blocker(
            state_dir=STATE_DIR, running_revision=running)
    except (update_transaction.UpdateError, OSError, ValueError) as exc:
        # A broken update state (no device id, an unwritable or foreign private
        # directory, corrupt records) fails closed into a 503 refusal instead of
        # killing the relay before it could serve even reads.
        UPDATE_BARRIER = {"transactionId": None,
                          "reason": "update state could not be read: %s" % exc}
    if UPDATE_BARRIER is not None:
        _log("update barrier holds admission closed: " + UPDATE_BARRIER.get("reason", ""))


def _drain_counts():
    """The port-wide counts a held drain waits on. Call with LOCK held.

    ``active`` is the real slot count, so a cancelled running adapter (which
    keeps its slot until its worker returns) is still counted. Queued are the
    accepted tasks; each nonterminal workflow counts once, which covers a run
    between steps, in a retry delay or about to fan out — its child tasks are
    counted in ``active``/``queued`` once they exist.
    """
    return {"active": ACTIVE,
            "queued": sum(1 for task in QUEUE if task["status"] == "queued"),
            "workflows": WORKFLOW_ENGINE.active_count()}


def _drain_state(counts):
    """The public view of a held drain, without the capability. LOCK held."""
    return {"transactionId": DRAIN["transactionId"], "revision": DRAIN["revision"],
            "quiesced": not (counts["active"] or counts["queued"]
                             or counts["workflows"]), **counts}


def _drain_request_params(body=None, query=None, capability_required=True):
    """Validate a drain request's three bound fields from its body or query.

    Returns ``(transaction, revision, capability)`` or ``(None, error)``.
    Malformed input is refused here, so no malformed request can ever be
    answered as a free or idle drain.
    """
    if body is None and query is None:
        return None, {"error": "invalid_request", "message": "no drain parameters"}
    source = body if body is not None else query
    transaction = source.get("transactionId") if isinstance(source, dict) else None
    if not isinstance(transaction, str) or not DRAIN_TRANSACTION_RE.fullmatch(transaction):
        return None, {"error": "invalid_transaction_id",
                      "message": "transactionId must match [A-Za-z0-9_.~-] and be at most "
                                 "128 characters"}
    revision = source.get("revision")
    if not isinstance(revision, str) or not DRAIN_COMMIT_RE.fullmatch(revision):
        return None, {"error": "invalid_revision",
                      "message": "revision must be a 40-hex commit"}
    capability = source.get("capability")
    if capability_required and (not isinstance(capability, str)
                                or not DRAIN_CAPABILITY_RE.fullmatch(capability)):
        return None, {"error": "invalid_capability",
                      "message": "capability must be a 64-hex token the relay issued"}
    return (transaction, revision, capability), None


def _drain_acquire(body):
    """POST acquire: hold the shared drain for one transaction, atomically.

    The lock and the admitted-work counts move together here: an acquire that
    races a submission can never observe a queue that both exists and counts
    as zero. Only the transaction that holds the drain may name it again, and
    that answers with the capability the relay already minted: a lost acquire
    response would otherwise strand the hold with a token nobody received and
    keep admission closed until a restart. Every other transaction is refused,
    and reopening admission stays the explicit release with the held capability.

    The optional ``requestId`` is one acquire call's own name, repeated on
    every attempt that call makes. The relay keeps it with the hold, so the
    reissue can say whether it recovers the very request that created the hold
    (``recovered``) or merely shows an existing hold to a later caller — the
    difference between a consumer releasing its own hold and a foreign one.
    """
    params, problem = _drain_request_params(body, capability_required=False)
    if problem:
        return 400, problem
    transaction, revision, _capability = params
    request_id = body.get("requestId") if isinstance(body, dict) else None
    if request_id is not None and (not isinstance(request_id, str)
                                   or not DRAIN_TRANSACTION_RE.fullmatch(request_id)):
        return 400, {"error": "invalid_request_id",
                     "message": "requestId must match [A-Za-z0-9_.~-] and be at most "
                                "128 characters"}
    global DRAIN
    with LOCK:
        counts = _drain_counts()
        if DRAIN is not None:
            if DRAIN["transactionId"] != transaction:
                return 409, {"error": "drain_held",
                             "message": "A drain is already held by transaction %s"
                                        % DRAIN["transactionId"],
                             "heldBy": DRAIN["transactionId"]}
            if revision != DRAIN["revision"]:
                return 409, {"error": "revision_mismatch",
                             "message": "the drain was acquired for revision %s"
                                        % DRAIN["revision"]}
            # The creating call asking again recovers its own lost answer: the
            # name it repeats is the one the hold was made with, so it gets the
            # capability back. Any other caller may see the hold, but not the
            # capability: releasing is the holder's act, and the holder's name
            # is public in the 409 above.
            created_with = DRAIN.get("requestId")
            recovered = bool(request_id and created_with
                             and hmac.compare_digest(request_id, created_with))
            view = _drain_state(counts)
            view["held"] = True
            if recovered:
                view["capability"] = DRAIN["capability"]
            view["reacquired"] = True
            view["recovered"] = recovered
            return 200, view
        if revision != REVISION["commit"]:
            return 409, {"error": "revision_mismatch",
                         "message": "the relay runs revision %s, not %s"
                                    % (REVISION["commit"], revision)}
        DRAIN = {"transactionId": transaction, "revision": revision,
                 "capability": secrets.token_hex(32), "startedAt": now_iso(),
                 "requestId": request_id}
        view = _drain_state(counts)
        view["held"] = True
        view["capability"] = DRAIN["capability"]
        view["reacquired"] = False
        view["recovered"] = False
        return 200, view


def _drain_status(transaction, revision, capability):
    """GET status: acknowledge this holder's quiescence. Only the relay says "idle".

    Unknown transactions, wrong revisions and wrong capabilities are errors,
    and no error answer may read as a free drain: the state in LOCK is the
    only source of the truth, including "not held" while this capability is
    alive (the hold has no expiry; a server that restarted owes no verdict).
    """
    with LOCK:
        counts = _drain_counts()
        if DRAIN is None:
            return 409, {"error": "drain_not_held",
                         "message": "No drain is held; nothing this capability may "
                                    "still own is holding admission closed"}
        if not hmac.compare_digest(capability.encode("utf-8"),
                                   DRAIN["capability"].encode("utf-8")):
            return 403, {"error": "capability_mismatch"}
        if transaction != DRAIN["transactionId"]:
            return 409, {"error": "transaction_mismatch",
                         "message": "the drain is held by transaction %s"
                                    % DRAIN["transactionId"]}
        if revision != DRAIN["revision"]:
            return 409, {"error": "revision_mismatch",
                         "message": "the drain was acquired for revision %s"
                                    % DRAIN["revision"]}
        view = _drain_state(counts)
        view["held"] = True
        return 200, view


def _drain_release(transaction, revision, capability):
    """DELETE release: reopen admission with this exact capability only."""
    global DRAIN
    with LOCK:
        if DRAIN is None:
            return 409, {"error": "drain_not_held"}
        if not hmac.compare_digest(capability.encode("utf-8"),
                                   DRAIN["capability"].encode("utf-8")):
            return 403, {"error": "capability_mismatch"}
        if transaction != DRAIN["transactionId"]:
            return 409, {"error": "transaction_mismatch",
                         "message": "the drain is held by transaction %s"
                                    % DRAIN["transactionId"]}
        if revision != DRAIN["revision"]:
            return 409, {"error": "revision_mismatch",
                         "message": "the drain was acquired for revision %s"
                                    % DRAIN["revision"]}
        DRAIN = None
        return 200, {"released": True, "transactionId": transaction, **_drain_counts()}


def _internal_create_task(request):
    """The workflow engine's admission path for the children of live runs.

    A held drain blocks new external admissions, but a workflow the relay
    already accepted must still reach its own child tasks while the update
    waits. This module-level trusted path is bound into the engine at start
    up; no request body field selects it, so a caller cannot buy a bypass by
    sending a flag.
    """
    return _create_task(request, _internal=True)


def _workflow_create_task(request, workflow_id, step_id):
    return _create_task(request, _internal=True, _history_context={
        "workflowId": workflow_id, "stepId": step_id})


def _default_communication(agent_type):
    return "none" if agent_type == "http" else "poll"


def _agent_communication(agent):
    return agent.get("communication", _default_communication(agent.get("type")))


def _communication_for(agent_id):
    """The declared capability of a registered agent, or None when it is not loaded."""
    agent = AGENTS.get(agent_id)
    return _agent_communication(agent) if agent is not None else None


def _team_role_for(agent_id, role_id, allow_unresolved=True):
    """Resolve a team participant's role from the agent and the top-level registry map.

    Returns ``{"role": role or None, "unresolved": bool}`` or ``{"error": (code, message)}``.
    A role an agent does not declare is refused; a role missing from a registry that defines
    none is an explicit legacy fallback rather than an invented instruction set.
    """
    agent = AGENTS.get(agent_id)
    if agent is None:
        return {"error": ("agent_not_configured",
                          "Assignment participant has no configured agent")}
    if not isinstance(role_id, str) or not role_id.strip():
        return {"error": ("invalid_role", "Participant role must be a nonempty string")}
    declared = agent.get("roles") or []
    if declared and role_id not in declared:
        return {"error": ("role_not_supported",
                          f"Participant role {role_id} is not one agent {agent_id} declares "
                          f"({', '.join(declared)})")}
    role = REGISTRY_ROLES.get(role_id)
    if role is None:
        if allow_unresolved:
            return {"role": None, "unresolved": True}
        return {"error": ("unknown_role",
                          f"The registry defines no role {role_id} "
                          f"({', '.join(sorted(REGISTRY_ROLES)) or 'none'})")}
    if role["delivery"] == "adapter" and agent["type"] == "command":
        return {"error": ("role_delivery_unsupported",
                          f"Role {role_id} uses adapter delivery, and command agent {agent_id} "
                          "receives its input on the command line")}
    return {"role": role, "unresolved": False}


def _team_executor(store):
    global TEAM_EXECUTOR
    if TEAM_EXECUTOR is None or TEAM_EXECUTOR.store is not store:
        TEAM_EXECUTOR = TeamExecutor(store, _team_create_child, lookup_task,
                                     communication_for=_communication_for,
                                     role_for=_team_role_for)
    return TEAM_EXECUTOR


def _remember_team_token(token, run_id, participant_id, scope="participant"):
    with TEAM_CREDENTIALS_LOCK:
        TEAM_CREDENTIALS[hashlib.sha256(token.encode("utf-8")).hexdigest()] = (
            run_id, participant_id, scope)


def _forget_team_token(token):
    with TEAM_CREDENTIALS_LOCK:
        TEAM_CREDENTIALS.pop(hashlib.sha256(token.encode("utf-8")).hexdigest(), None)


def _revoke_run_credentials(run_id):
    with TEAM_CREDENTIALS_LOCK:
        for key, scope in list(TEAM_CREDENTIALS.items()):
            if scope[0] == run_id:
                TEAM_CREDENTIALS.pop(key, None)


def _team_waker(store):
    global TEAM_WAKER
    if TEAM_WAKER is None or TEAM_WAKER.store is not store:
        TEAM_WAKER = TeamWake(store, lambda run_id, assignment_id, request_id, provenance:
                              _team_dispatch_callback(store, run_id, assignment_id, request_id, provenance),
                              communication_for=_communication_for)
    return TEAM_WAKER


def _wake_team(store, run_id, participant_id=None):
    outcomes = _team_waker(store).wake(run_id, participant_id)
    for result in outcomes:
        if result.get("status") == "failed":
            logging.warning("team wake failed run=%s assignment=%s reason=%s",
                            run_id, result.get("assignment_id"), result.get("reason"))
    return outcomes


def _team_create_child(request):
    """Submit using the per-call participant capability and optional owned worktree."""
    task_request = dict(request)
    role = task_request.pop("_team_role", _ROLE_UNSET)
    precomposed = bool(task_request.pop("_team_role_precomposed", False))
    if getattr(TEAM_DISPATCH_CONTEXT, "read_only", False):
        task_request["readOnly"] = True
    return _create_task(task_request, _internal=True,
                        _team_token=TEAM_DISPATCH_CONTEXT.token,
                        _team_cwd=TEAM_DISPATCH_CONTEXT.cwd,
                        _team_workspace=TEAM_DISPATCH_CONTEXT.workspace,
                        _team_participant=TEAM_DISPATCH_CONTEXT.participant_id,
                        _team_role=role, _team_precomposed=precomposed,
                        _team_communication=TEAM_DISPATCH_CONTEXT.communication,
                        _history_context={"teamId": TEAM_DISPATCH_CONTEXT.run_id,
                                          "assignmentId": TEAM_DISPATCH_CONTEXT.assignment_id,
                                          "participantId": TEAM_DISPATCH_CONTEXT.participant_id})


def _team_read_only_communication_refusal(agent, communication):
    if (communication != "none" and (agent.get("readOnly") or {}).get("sandbox")
            and _sandbox_available() and _owner_token_in_environment()):
        return (
            "The relay process has AGENT_RELAY_TOKEN or A2A_RELAY_TOKEN in its environment, so a "
            "sandboxed read-only team task could read the owner token now that the relay port is "
            "reachable. Start the relay with that variable unset and a token file, then retry.")
    return None


def _team_dispatch_callback(store, run_id, assignment_id, request_id, provenance=None):
    run = store.get_run(run_id)
    after_seq = max((event.get("seq", 0) for event in run.get("events", [])), default=0)
    assignment = next((item for item in run["assignments"] if item["id"] == assignment_id), None)
    if assignment is None:
        raise TeamExecutionError(404, "assignment_not_found", "Assignment was not found")
    prior_provenance = store.get_dispatch_provenance(run_id, assignment_id, assignment["revision"])
    if prior_provenance is not None:
        if provenance is None:
            provenance = prior_provenance
        after_seq = prior_provenance.get("after_seq", after_seq)
    elif provenance and isinstance(provenance.get("after_seq"), int):
        after_seq = provenance["after_seq"]
    participant = next(p for p in run["participants"] if p["id"] == assignment["participant_id"])
    agent = AGENTS.get(participant.get("agentId"))
    if agent is None:
        raise TeamExecutionError(409, "agent_not_configured", "Assignment participant has no configured agent")
    executor = _team_executor(store)
    # Admission comes before provisioning: a refused dispatch must not add a
    # branch or worktree the user never asked for.
    existing = executor.admit(run_id, assignment_id, request_id)
    read_only = assignment.get("purpose") in ("research", "review")
    communication = _agent_communication(agent)
    if existing is None and read_only:
        refusal = _team_read_only_communication_refusal(agent, communication)
        if refusal:
            raise TeamExecutionError(409, "team_owner_token_exposed", refusal)
    cwd = None
    branch = None
    source, base = None, None
    if existing is not None:
        # A retry reuses the recorded context; it must not be rewritten as
        # "no worktree" just because provisioning was skipped.
        recorded = prior_provenance or provenance
        if recorded:
            source, base = recorded.get("source_repo"), recorded.get("base_commit")
            if prior_provenance is not None:
                branch, cwd = prior_provenance.get("branch"), prior_provenance.get("worktree")
    if existing is None:
        editing = assignment.get("purpose") in EDITING_PURPOSES
        if provenance is not None:
            source_value = provenance.get("source_repo")
            base_value = provenance.get("base_commit")
            if source_value is not None or base_value is not None:
                if (not isinstance(source_value, str) or not os.path.isabs(source_value)
                        or not isinstance(base_value, str)):
                    raise TeamExecutionError(
                        400, "invalid_worktree",
                        "sourceRepo must be an absolute path and baseCommit must be a string")
        has_worktree = bool(provenance and provenance.get("source_repo")
                            and provenance.get("base_commit"))
        if editing and not has_worktree:
            raise TeamExecutionError(
                400, "worktree_required",
                "Editing assignments require sourceRepo and baseCommit")
    if existing is None and provenance:
        source, base = provenance.get("source_repo"), provenance.get("base_commit")
        if source and base:
            if not _team_source_allowed(agent, source):
                raise TeamExecutionError(403, "source_repo_not_allowed", "Recorded source repository is outside configured roots")
            source = os.path.realpath(source)
            try:
                worktree = provision_edit_worktree(source, STATE_DIR, run_id, participant["id"], base,
                                                   TRUSTED_GIT, revision=assignment["revision"])
            except WorktreeError as exc:
                raise TeamExecutionError(400, "worktree_failed", str(exc)) from exc
            cwd, branch = worktree["cwd"], worktree["branch"]
    if existing is None and assignment.get("purpose") in EDITING_PURPOSES and cwd is None:
        raise TeamExecutionError(409, "worktree_provenance_missing", "Editing assignment has no recorded worktree context")
    token = None
    if communication != "none":
        token = secrets.token_urlsafe(32)
        _remember_team_token(token, run_id, participant["id"],
                             scope="read_only" if read_only else "participant")
    TEAM_DISPATCH_CONTEXT.run_id = run_id
    TEAM_DISPATCH_CONTEXT.assignment_id = assignment_id
    TEAM_DISPATCH_CONTEXT.token = token
    TEAM_DISPATCH_CONTEXT.cwd = cwd
    TEAM_DISPATCH_CONTEXT.workspace = source if cwd else None
    TEAM_DISPATCH_CONTEXT.participant_id = participant["id"]
    TEAM_DISPATCH_CONTEXT.read_only = read_only
    TEAM_DISPATCH_CONTEXT.communication = communication
    try:
        attempt = executor.dispatch(run_id, assignment_id, request_id)
    except Exception:
        if token:
            _forget_team_token(token)
        raise
    finally:
        TEAM_DISPATCH_CONTEXT.run_id = TEAM_DISPATCH_CONTEXT.assignment_id = None
        TEAM_DISPATCH_CONTEXT.token = TEAM_DISPATCH_CONTEXT.cwd = None
        TEAM_DISPATCH_CONTEXT.workspace = None
        TEAM_DISPATCH_CONTEXT.participant_id = None
        TEAM_DISPATCH_CONTEXT.read_only = False
        TEAM_DISPATCH_CONTEXT.communication = None
    task = lookup_task(attempt.get("task_id")) if attempt.get("task_id") else None
    if token and (not task or task.get("_team_token") != token):
        _forget_team_token(token)
    if attempt.get("task_id"):
        store.record_dispatch_provenance(run_id, assignment_id, assignment["revision"], source, base,
                                         branch=branch, worktree=cwd, after_seq=after_seq)
    _drain()
    return attempt


def _team_resume(store, run_id, assignment_id):
    """Resume an interrupted edit from its branch tip on a new revision."""
    run = store.get_run(run_id)
    assignment = next((item for item in run["assignments"] if item["id"] == assignment_id), None)
    if assignment is None:
        raise TeamExecutionError(404, "assignment_not_found", "Assignment was not found")
    if assignment.get("purpose") not in EDITING_PURPOSES:
        raise TeamExecutionError(409, "resume_not_editing",
                                 "Only prototype and implementation assignments can resume")
    provenance = store.get_dispatch_provenance(run_id, assignment_id, assignment["revision"])
    if provenance is None:
        raise TeamExecutionError(409, "resume_provenance_missing",
                                 "The assignment has no recorded worktree to resume")
    attempts = [item for item in store.list_attempts(run_id)
                if item.get("assignment_id") == assignment_id]
    latest = max(attempts, key=lambda item: (item.get("created") or 0, item["id"]), default=None)
    if latest is None or latest.get("status") != "interrupted":
        raise TeamExecutionError(409, "resume_not_interrupted", "Only an interrupted attempt can resume")
    try:
        point = checkpoint_for(provenance, TRUSTED_GIT)
    except WorktreeError as exc:
        raise TeamExecutionError(409, "resume_no_checkpoint", str(exc)) from exc
    if point["unsafe"]:
        raise TeamExecutionError(409, "checkpoint_unsafe",
                                 "The checkpoint commits secret paths: " + ", ".join(point["unsafe"]))
    if point["commit"] == provenance.get("base_commit"):
        raise TeamExecutionError(409, "checkpoint_missing",
                                 "The stopped attempt made no commit after its base")
    participant = next((item for item in run["participants"]
                        if item["id"] == assignment["participant_id"]), None)
    if participant is None or not participant.get("agentId"):
        raise TeamExecutionError(409, "agent_not_configured",
                                 "Assignment participant has no configured agent")
    agent = AGENTS.get(participant["agentId"])
    if agent is None:
        raise TeamExecutionError(409, "agent_not_configured",
                                 "Assignment participant has no configured agent")
    if not _team_source_allowed(agent, provenance.get("source_repo")):
        raise TeamExecutionError(403, "source_repo_not_allowed",
                                 "Recorded source repository is outside configured roots")
    request_id = "resume:" + hashlib.sha256(
        "\0".join((run_id, assignment_id, latest["id"], point["commit"])).encode("utf-8")).hexdigest()
    # Admission comes before the durable revision bump, exactly as a fresh dispatch
    # does; a refused resume must leave the assignment at its old revision.
    existing = _team_executor(store).admit(run_id, assignment_id, request_id)
    if existing is not None:
        return {"attempt": existing, "checkpoint": point["commit"],
                "revision": assignment["revision"], "priorAttempt": latest["id"]}
    revision = store.resume_assignment(run_id, assignment_id, point["commit"], latest["id"])
    try:
        attempt = _team_dispatch_callback(store, run_id, assignment_id, request_id,
                                          {"source_repo": provenance.get("source_repo"),
                                           "base_commit": point["commit"]})
    except BaseException:
        # A failure after the bump would strand the assignment at a revision with no
        # provenance and no attempt, so put the old revision and event back.
        try:
            store.abort_resume(run_id, assignment_id, revision)
        except Exception:
            logging.exception("resume rollback failed run=%s assignment=%s revision=%s",
                              run_id, assignment_id, revision)
        raise
    return {"attempt": attempt, "checkpoint": point["commit"], "revision": revision,
            "priorAttempt": latest["id"]}


def _auto_resume(store, run):
    """Resume one interrupted edit per assignment when the run opts in."""
    if run.get("closed") or not run.get("limits", {}).get("auto_resume"):
        return []
    permanent = ("checkpoint_missing", "checkpoint_unsafe", "resume_no_checkpoint",
                 "resume_not_editing", "resume_limit", "resume_not_interrupted",
                 "resume_provenance_missing", "agent_not_configured",
                 "source_repo_not_allowed", "run_closed", "time_limit",
                 "communication_none", "role_not_supported", "team_owner_token_exposed",
                 "worktree_failed")
    attempts = store.list_attempts(run["id"])
    outcomes = []
    for assignment in run.get("assignments", []):
        if assignment.get("purpose") not in EDITING_PURPOSES:
            continue
        assignment_attempts = [item for item in attempts
                               if item.get("assignment_id") == assignment["id"]]
        latest = max(assignment_attempts, key=lambda item: (item.get("created") or 0, item["id"]),
                     default=None)
        if latest is None or latest.get("status") != "interrupted":
            continue
        if latest.get("assignment_revision") != assignment["revision"]:
            continue
        if store.resume_blocked(run["id"], assignment["id"], latest["id"]):
            continue
        try:
            outcomes.append(_team_resume(store, run["id"], assignment["id"]))
        except (TeamExecutionError, TeamError) as exc:
            if exc.code == "resume_stale":
                continue
            if exc.code in permanent:
                store.record_resume_blocked(run["id"], assignment["id"], latest["id"], exc.code)
            else:
                logging.warning("auto resume failed run=%s assignment=%s reason=%s",
                                run["id"], assignment["id"], exc.code)
    return outcomes


def _refresh_team_run(store, run_id):
    executor = _team_executor(store)
    for attempt in store.list_attempts(run_id):
        if attempt.get("status") in ("preparing", "queued", "running", "submission_unknown"):
            updated = executor.refresh(run_id, attempt["id"])
            if updated.get("status") in ("completed", "failed", "timed_out", "cancelled", "interrupted"):
                task = lookup_task(updated.get("task_id")) if updated.get("task_id") else None
                token = task.get("_team_token") if task else None
                if token:
                    _forget_team_token(token)


def _team_reconcile_loop():
    while not TEAM_RECONCILER_STOP.wait(2):
        store = TEAM_STORE
        if store is None:
            continue
        # Listing opens the store connection, which HTTP handler threads hold under
        # BEGIN IMMEDIATE; a lock or I/O failure here must not end this thread.
        try:
            runs = store.list_runs()
        except Exception:
            logging.exception("team run listing failed")
            continue
        for run in runs:
            try:
                _refresh_team_run(store, run["id"])
                _auto_resume(store, run)
                _wake_team(store, run["id"])
            except Exception:
                logging.exception("team run reconciliation failed run=%s", run["id"])


def _team_view(store, run_id, principal, owner):
    view = store.main_view(run_id)
    for participant in view.get("participants", []):
        if participant.get("role") == "lead":
            continue
        agent = AGENTS.get(participant.get("agentId"))
        if agent is None:
            continue
        participant["communication"] = _agent_communication(agent)
        participant["roles"] = list(agent.get("roles") or [])
        resolution = _team_role_for(participant["agentId"], participant.get("role"))
        participant["roleUnresolved"] = bool(resolution.get("unresolved"))
    inbox = view.pop("inbox", {})
    if owner:
        view["inbox"] = inbox
    else:
        participant_id = principal[1]
        view["inbox"] = {participant_id: inbox.get(participant_id, [])}
        view["events"] = [event for event in view["events"]
                           if (event.get("recipient") in (None, participant_id)
                               or event.get("actor") == participant_id)
                           and (event.get("actor") in (participant_id, "lead")
                                or event.get("recipient") == participant_id)]
        # An assignment carries the task text for one worker and an attempt carries
        # its prompt and result, so a participant sees only its own. The lead's
        # assignment event repeats that text, so the event filter drops the ones
        # addressed to another participant.
        mine = {assignment["id"] for assignment in view["assignments"]
                if assignment.get("participant_id") == participant_id}
        view["assignments"] = [assignment for assignment in view["assignments"]
                               if assignment["id"] in mine]
        view["attempts"] = [attempt for attempt in view.get("attempts", [])
                            if attempt.get("assignment_id") in mine]
        # Dispatch provenance carries host paths for every assignment; only the
        # owner's view spans the whole run.
        view.pop("provenance", None)
        if len(principal) > 2 and principal[2] == "read_only":
            # The restricted view is also returned after a message post.
            # Never include private board collections or unaddressed lead events.
            scoped_event_kinds = (*MESSAGE_KINDS, "assignment")
            view["events"] = [event for event in view["events"]
                              if event["kind"] in scoped_event_kinds
                              and participant_id in (event.get("recipient"), event.get("actor"))]
            fields = ("id", "objective", "lead", "phase", "spec", "approved", "closed",
                      "participants", "assignments", "attempts", "events", "inbox")
            return {field: view[field] for field in fields}
    return view


def _create_task(request, _internal=False, _team_token=None, _team_cwd=None, _team_workspace=None, _team_participant=None,
                 _team_role=_ROLE_UNSET, _team_precomposed=False, _team_communication=None,
                 _doorway=False, _worker_id=None, _history_context=None):
    """Validate one task request and enqueue it. Returns ``(status, body)``.

    Called by ``POST /v1/tasks``, so every task request is validated in one place.
    The ``_internal`` path is accepted only from the workflow engine (see
    ``_internal_create_task``); nothing a caller sends reaches it. A team dispatch may override
    the agent's default role with the participant's registry role.
    """
    if not isinstance(request, dict):
        return 400, {"error": "invalid_request"}
    if _worker_id is not None:
        if "parentTaskId" in request and request["parentTaskId"] != _worker_id:
            return 403, {"error": "forbidden"}
        with LOCK:
            if not _worker_live(_worker_id):
                return 401, {"error": "unauthorized"}
            parent_session = TASKS[_worker_id]["sessionId"]
        request = dict(request, parentTaskId=_worker_id)
        if "sessionId" not in request:
            request["sessionId"] = parent_session
    if not _doorway and ({"doorwayPin", "doorwayAuto", "doorwayState"} & set(request)):
        return 400, {"error": "unknown_field", "message": "doorway fields require /v1/doorway-tasks"}
    unknown = sorted(set(request) - TASK_FIELDS)
    if unknown:
        return 400, {"error": "unknown_field",
                     "message": f"Unknown request field: {unknown[0]}"}
    agent = AGENTS.get(request.get("agentId"))
    if agent is None:
        return 404, {"error": "unknown_agent"}
    role = active_role(agent) if _team_role is _ROLE_UNSET else _team_role
    precomposed = bool(_team_precomposed)
    if _doorway:
        reason = native_worker.admission_refusal(agent, request, os.environ.get("AGENT_RELAY_DOORWAY_STATE", ""))
        if reason:
            return 400, {"error": "doorway_policy_mismatch", "message": reason}
    input_text = request.get("input")
    if not _valid(input_text, MAX_BODY):
        return 400, {"error": "input_required"}
    if not _encodable(input_text):
        # A JSON escape can decode to a lone surrogate, which the later size check would fail to
        # encode; refuse the text itself, naming the field, instead of answering 500.
        return 400, {"error": "invalid_input",
                     "message": "input must be UTF-8 text; it contains an unpaired surrogate"}
    session_id = request.get("sessionId")
    if session_id is not None and not _valid(session_id):
        return 400, {"error": "invalid_session_id"}
    request_id = request.get("requestId")
    if request_id is not None and not _valid(request_id):
        return 400, {"error": "invalid_request_id"}
    timeout_ms = request.get("timeoutMs")
    if timeout_ms is not None and not _is_positive_int(timeout_ms):
        return 400, {"error": "invalid_timeout"}
    parent_id = request.get("parentTaskId")
    if parent_id is not None and not _valid(parent_id):
        return 400, {"error": "invalid_parent_task_id"}
    options, _, option_error = _resolve_options(agent, request.get("options"))
    if option_error:
        return 400, {"error": option_error[0], "message": option_error[1]}
    # Present but not a boolean (even null) is refused: a safety flag must not fall back to writable.
    read_only = request.get("readOnly", False)
    if not isinstance(read_only, bool):
        return 400, {"error": "invalid_read_only",
                     "message": "readOnly must be true or false"}
    refusal = _read_only_refusal(agent) if read_only else None
    if refusal:
        return 400, {"error": "read_only_unsupported", "message": refusal}
    requested_cwd = request.get("cwd")
    cwd_agent = agent
    if _team_cwd is not None:
        if requested_cwd is not None and os.path.realpath(requested_cwd) != os.path.realpath(_team_cwd):
            return 400, {"error": "invalid_cwd", "message": "team worktree cwd is server selected"}
        requested_cwd = _team_cwd
        # The source checkout was checked against this agent's configured roots before worktree
        # provisioning. Admit only the exact server-created worktree for this one child task.
        cwd_agent = {**agent, "allowedRoots": [*(agent.get("allowedRoots") or []), _team_cwd]}
    task_cwd, cwd_error = _resolve_task_cwd(cwd_agent, requested_cwd)
    if cwd_error:
        if cwd_error == "cwd_not_allowed":
            message = f"cwd is not inside an allowed root for agent {agent['id']}"
        elif cwd_error == "malformed_cwd":
            # No directory can be created from a NUL or an unpaired surrogate, so naming the
            # directory as missing sends the caller down a path that cannot work.
            message = "cwd must be a UTF-8 path without NUL bytes or unpaired surrogates"
            cwd_error = "invalid_cwd"
        else:
            message = f"cwd is not a directory: {request.get('cwd')}"
        return 400, {"error": cwd_error, "message": message}
    if _doorway:
        try:
            current_pin = native_worker.registry_pin(agent, task_cwd)
        except (OSError, ValueError) as exc:
            return 400, {"error": "doorway_policy_mismatch", "message": str(exc)}
        if not hmac.compare_digest(current_pin, request["doorwayPin"]):
            return 400, {"error": "doorway_policy_mismatch",
                         "message": "doorwayPin does not match the current registry and cwd"}
    # Without a cwd the sandbox would have no tree to protect, so the run would not be read-only.
    no_cwd = _cwd_required(agent, task_cwd) if read_only else None
    if no_cwd:
        return 400, {"error": "cwd_required", "message": no_cwd}
    bad_input = _input_refusal(agent, _composed_input(agent, input_text, role, precomposed)) if read_only else None
    if bad_input:
        return 400, {"error": "invalid_input", "message": bad_input}
    if agent["type"] == "command" and len(input_text.encode("utf-8")) > MAX_COMMAND_INPUT:
        return 413, {"error": "command_input_too_large"}
    # A role's instructions share the command line with the caller's input, so a registry that
    # declares a long one can make an otherwise acceptable input too large. Refuse it here, so the
    # caller sees why instead of a task that dies at spawn.
    overflow = _role_overflow(agent, input_text, role, precomposed)
    if overflow:
        return 413, {"error": overflow[0], "message": overflow[1]}
    if timeout_ms is not None:
        task_timeout = timeout_ms
    elif agent.get("timeoutMs"):
        task_timeout = agent["timeoutMs"]
    else:
        task_timeout = TIMEOUT_MS
    if MAX_TIMEOUT_MS and task_timeout > MAX_TIMEOUT_MS:
        return 400, {
            "error": "invalid_timeout",
            "message": f"timeoutMs exceeds A2A_RELAY_MAX_TIMEOUT_MS ({MAX_TIMEOUT_MS})"}
    request_key = None if request_id is None else f"{agent['id']}\0{request_id}"
    def replay():
        prior = REQUEST_IDS.get(request_key) if request_key else None
        if prior is not None:
            if (prior["input"] != input_text
                    or prior.get("_doorway_pin") != request.get("doorwayPin")
                    or prior.get("_doorway_auto", False) != request.get("doorwayAuto", False)
                    or prior.get("_requested_session_id") != session_id
                    or prior.get("_requested_timeout_ms") != timeout_ms
                    or prior.get("_requested_cwd") != request.get("cwd")
                    or prior.get("options") != options
                    or bool(prior.get("readOnly")) != read_only
                    or prior.get("parentTaskId") != parent_id):
                return 409, {"error": "idempotency_conflict"}
            return 200, visible(prior)
        return None

    # Replays must not wait on filesystem inspection. Recheck under the admission
    # lock after inspection because a concurrent request may have created one.
    with LOCK:
        if _worker_id is not None and not _worker_live(_worker_id):
            return 401, {"error": "unauthorized"}
        existing = replay()
        if existing is not None:
            return existing
    launch = _worker_launchability(agent, task_cwd) if not _internal else None
    with LOCK:
        if _worker_id is not None and not _worker_live(_worker_id):
            return 401, {"error": "unauthorized"}
        existing = replay()
        if existing is not None:
            return existing
        # The drain gate sits inside this locked section, after the replay
        # answer, so an idempotent replay keeps its 200 during a drain and no
        # newly created task can bypass the check between read and queue.
        if not _internal:
            refused = _admission_refusal()
            if refused:
                return refused
        # waitMs only names the wait the caller means to use next and is never stored, so a replay
        # (which creates nothing) ignores it above; a new submission is refused here, before parent
        # accounting or creation, so a caller that gets this error holds no task ID for a task.
        if "waitMs" in request and not _is_valid_wait(request["waitMs"]):
            return 400, _invalid_wait()
        parent = TASKS.get(parent_id) if parent_id is not None else None
        if parent_id is not None:
            if parent is None:
                return 400, {"error": "unknown_parent_task"}
            # A child always inherits its parent's scope, regardless of caller input.
            session_scope = parent["_scope_session"]
            workspace_scope = parent["_scope_workspace"]
        else:
            session_scope = session_id
            workspace_scope = _team_workspace or task_cwd or agent.get("cwd")
        try:
            policy = prefs.resolved(workspace=workspace_scope, session_id=session_scope, task_id=parent_id)
        except (ValueError, OSError) as exc:
            return 400, {"error": "invalid_policy", "message": str(exc)}
        if parent and parent.get("_policy"):
            policy = dict(policy or parent["_policy"])
            for key in ("concurrency", "maxTasks", "maxDepth", "timeoutMs"):
                policy[key] = min(policy[key], parent["_policy"][key])
        if policy:
            if timeout_ms is not None and timeout_ms > policy["timeoutMs"]:
                return 400, {"error": "invalid_timeout", "message": "timeoutMs exceeds delegation policy"}
            task_timeout = min(task_timeout, policy["timeoutMs"])
        if parent is not None:
            refused = _delegation_error(parent, agent, policy)
            if refused:
                status, error, message = refused
                return status, {"error": error, "message": message}
        # Internal attempts must reach dispatch so workflow retries remain meaningful.
        # A registry reload invalidates this snapshot; dispatch handles that race.
        if launch and launch["status"] == "blocked" and AGENTS.get(agent["id"]) is agent:
            return 503, {"error": "agent_not_launchable", "message": launch["message"],
                         "launchability": launch}
        if not _make_room():
            return 503, {"error": "task_capacity_reached"}
        task = {
            "id": str(uuid.uuid4()),
            "sessionId": session_id or str(uuid.uuid4()),
            "agentId": agent["id"],
            "input": input_text,
            "status": "queued",
            "createdAt": now_iso(),
            "timeoutMs": task_timeout,
        }
        if parent is not None:
            for key in ("workflowId", "stepId", "teamId", "assignmentId", "participantId"):
                if key in parent:
                    task[key] = parent[key]
        if _history_context:
            task.update(_history_context)
        task["_scope_workspace"] = workspace_scope
        task["_scope_session"] = session_scope or task["sessionId"]
        task["_policy"] = policy
        if _doorway:
            task["_doorway_pin"] = request["doorwayPin"]
            task["_doorway_auto"] = request["doorwayAuto"]
            if task["_doorway_auto"]:
                task["_doorway_state"] = request["doorwayState"]
        if parent is None:
            task.update(depth=0, _lineage=[agent["id"]], _delegated=0)
            task["_root"] = task
        else:
            task.update(parentTaskId=parent["id"], rootTaskId=parent["_root"]["id"], depth=parent["depth"] + 1,
                        _lineage=parent["_lineage"] + [agent["id"]], _root=parent["_root"])
        if task_cwd:
            task["cwd"] = task_cwd
        if options:
            task["options"] = options
        if read_only:
            task["readOnly"] = True
        if _team_token is not None:
            if not isinstance(_team_token, str) or not _team_token:
                return 500, {"error": "invalid_internal_team_token"}
            task["_team_token"] = _team_token
            task["_team_id"] = request.get("sessionId")
            task["_team_participant_id"] = _team_participant
        if _team_communication is not None:
            task["_team_communication"] = _team_communication
        if _team_role is not _ROLE_UNSET:
            task["_team_role"] = role
            task["_team_role_precomposed"] = precomposed
        if role is not None:
            # The prompt text itself is never stored on the task: inputChars and the digest tell a
            # caller which instructions are in force without echoing them into every poll.
            task["role"] = role["id"]
            task["rolePromptSha256"] = _role_sha(agent, role)
        if request_key:
            task["requestId"] = request_id
            task["_request_key"] = request_key
            task["_requested_session_id"] = session_id
            task["_requested_timeout_ms"] = timeout_ms
            task["_requested_cwd"] = request.get("cwd")
        try:
            _record_history(task)
        except sqlite3.Error:
            _log("error: could not record execution history admission", err=True)
            return 503, {"error": "history_unavailable"}
        if parent is not None:
            parent["_root"]["_delegated"] += 1
        if request_key:
            REQUEST_IDS[request_key] = task
        TASKS[task["id"]] = task
        QUEUE.append(task)
    return 202, visible(task)


def cancel_task(task):
    """Cancel a queued or running task in place and return it. ``None`` stays ``None``.

    A running task keeps its active slot until its worker returns, so the relay never runs
    more than MAX_ACTIVE adapters at once.
    """
    if task is None:
        return None
    with LOCK:
        if task["status"] in ("queued", "running"):
            if task["status"] == "running":
                _terminate_task(task)
                task["cancellation"] = _cancellation_mode(task.get("_adapter"))
            else:
                try:
                    QUEUE.remove(task)
                except ValueError:
                    pass
            _forget_worker_token(task)
            task["status"] = "cancelled"
            task["finishedAt"] = now_iso()
            task["_finished"] = time.monotonic()
            _record_history_transition(task)
            TASK_CONDITION.notify_all()
    return task



def lookup_task(task_id):
    with LOCK:
        return TASKS.get(task_id)


WORKFLOW_ENGINE = WorkflowEngine(
    lock=LOCK,
    condition=TASK_CONDITION,
    create_task=_internal_create_task,
    create_task_context=_workflow_create_task,
    drain_refusal=_admission_refusal,
    get_task=lookup_task,
    cancel_task=cancel_task,
    drain=_drain,
    agents=lambda: AGENTS,
    resolve_cwd=_resolve_task_cwd,
    max_steps=MAX_STEPS,
    max_workflows=MAX_WORKFLOWS,
    max_foreach=MAX_FOREACH,
    state_dir=STATE_DIR,
    max_body=MAX_BODY,
    max_command_input=MAX_COMMAND_INPUT,
    max_timeout_ms=MAX_TIMEOUT_MS,
    now=now_iso,
)


class RelayHTTPServer(ThreadingHTTPServer):
    def server_bind(self):
        # HTTPServer's reverse DNS lookup can stall local startup on macOS.
        if not is_loopback(self.server_address[0]):
            return super().server_bind()
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "agent-relay"

    def log_message(self, *args):  # silence per-request logging
        pass

    def _json(self, status, value, headers=None):
        body = json.dumps(value).encode("utf-8")
        self.send_response(status)
        self.send_header("content-type", "application/json")
        if status >= 400:
            # An error may leave the request body unread; never parse it as a next request.
            self.close_connection = True
            self.send_header("connection", "close")
        for name, header in (headers or {}).items():
            self.send_header(name, header)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self._handle("GET")

    def do_POST(self):
        self._handle("POST")

    def do_DELETE(self):
        self._handle("DELETE")

    def do_PUT(self):
        self._handle("PUT")

    def do_PATCH(self):
        self._handle("PATCH")

    def _delegation_route(self, method, path, parsed):
        if path.endswith("/proposals"):
            if method != "POST":
                return self._json(405, {"error": "method_not_allowed"})
            error, body = self._read_json_body()
            if error:
                return self._json(error, body)
            if not isinstance(body, dict) or set(body) - {"changes", "reason", "workspace", "sessionId", "taskId"} or not {"changes", "reason"} <= set(body):
                return self._json(400, {"error": "invalid_request"})
            try:
                result = prefs.propose(body["changes"], body["reason"], workspace=body.get("workspace"),
                                       session_id=body.get("sessionId"), task_id=body.get("taskId"))
            except (ValueError, OSError) as exc:
                return self._json(400, {"error": "invalid_request", "message": str(exc)})
            return self._json(201, result)
        if method != "GET":
            return self._json(405, {"error": "method_not_allowed"})
        if path.endswith("/history"):
            try:
                history = prefs.history()
            except (ValueError, OSError) as exc:
                return self._json(400, {"error": "invalid_request", "message": str(exc)})
            return self._json(200, {"history": history})
        params = parse_qs(parsed.query, keep_blank_values=True)
        if set(params) - {"workspace", "sessionId", "taskId"} or any(len(v) != 1 or not _valid(v[0], 4096 if k == "workspace" else 128) for k, v in params.items()):
            return self._json(400, {"error": "invalid_request"})
        workspace = params.get("workspace", [None])[0]
        session = params.get("sessionId", [None])[0]
        task_id = params.get("taskId", [None])[0]
        with LOCK:
            task = TASKS.get(task_id) if task_id else None
            active = ACTIVE
            if task:
                task = dict(task, _root=dict(task["_root"]))
        if task_id and task is None:
            return self._json(404, {"error": "unknown_task"})
        if task:
            workspace, session = task["_scope_workspace"], task["_scope_session"]
        try:
            policy = prefs.resolved(workspace=workspace, session_id=session, task_id=task_id)
            configured = policy is not None
            policy = policy if configured else {
                "profile": None, "mode": None, "concurrency": MAX_ACTIVE, "maxTasks": MAX_DELEGATED_TASKS,
                "maxDepth": MAX_DELEGATION_DEPTH, "timeoutMs": TIMEOUT_MS, "retries": None,
                "reviewers": None, "routing": None}
        except (ValueError, OSError) as exc:
            return self._json(400, {"error": "invalid_request", "message": str(exc)})
        if task and task.get("_policy"):
            policy = dict(policy if configured else task["_policy"])
            for key in ("concurrency", "maxTasks", "maxDepth", "timeoutMs"):
                policy[key] = min(policy[key], task["_policy"][key])
        policy = _policy_caps(policy)
        if path.endswith("/policy"):
            return self._json(200, {"configured": configured, "policy": policy})
        tree = None
        if task:
            used = task["_root"]["_delegated"]
            tree = {"used": used, "remaining": max(0, policy["maxTasks"] - used), "max": policy["maxTasks"]}
            if self._worker_id is not None:
                tree.update(depth=task["depth"], remainingDepth=max(0, policy["maxDepth"] - task["depth"]))
        return self._json(200, {"active": active, "max": policy["concurrency"], "tree": tree})

    def _handle(self, method):
        try:
            parsed = urlsplit(self.path)
            path = parsed.path
            query = parse_qs(parsed.query)
            origin = self.headers.get("origin")
            if origin is not None and origin not in ALLOWED_ORIGINS:
                # Browsers send Origin on cross-site requests; CLI and MCP clients do not.
                # The body is left unread, so drop the connection rather than parse it as a request.
                self.close_connection = True
                return self._json(403, {"error": "origin_not_allowed"})
            if path == "/board" or path.startswith("/board/"):
                if method == "GET":
                    return self._board_file(path)
                return self._json(405, {"error": "method_not_allowed"})
            principal = self._team_principal()
            owner = self._authorized()
            worker = None if owner else self._worker_principal()
            self._worker_id = worker
            team_path = path == "/v1/teams" or path.startswith("/v1/teams/")
            if path.startswith("/v1/") and not owner and principal is None and worker is None:
                self.close_connection = True
                return self._json(401, {"error": "unauthorized",
                                        "message": unauthorized_message()},
                                  headers={"www-authenticate": "Bearer"})
            if path.startswith("/v1/") and not owner and worker is None and (not team_path or principal is None):
                return self._json(403, {"error": "forbidden"})
            if worker is not None and path.startswith("/v1/"):
                allowed = ((path == "/v1/agents" and method == "GET")
                           or (path == "/v1/tasks" and method in ("GET", "POST"))
                           or (path in ("/v1/delegation/policy", "/v1/delegation/usage") and method == "GET")
                           or (re.fullmatch(r"/v1/tasks/[^/]+", path) and method in ("GET", "DELETE")))
                if not allowed:
                    return self._json(403, {"error": "forbidden"})
                match = re.fullmatch(r"/v1/tasks/([^/]+)", path)
                with LOCK:
                    live = _worker_live(worker)
                    child = TASKS.get(match.group(1)) if match else None
                    child_allowed = not match or bool(child and child.get("parentTaskId") == worker)
                if not live:
                    return self._json(401, {"error": "unauthorized"})
                if not child_allowed:
                    return self._json(404, {"error": "unknown_task"})
                if path.startswith("/v1/delegation/"):
                    params = parse_qs(parsed.query, keep_blank_values=True)
                    if set(params) - {"taskId"} or ("taskId" in params and params["taskId"] != [worker]):
                        return self._json(403, {"error": "forbidden"})
                    parsed = parsed._replace(query="taskId=" + worker)
            if (path.startswith("/v1/") and path != "/v1/status"
                    and not (method == "GET" and path in ("/v1/delegation/policy", "/v1/delegation/usage"))):
                with LOCK:
                    _purge_expired()
            if path == "/healthz":
                if method == "GET":
                    with LOCK:
                        active, queued = ACTIVE, sum(
                            1 for task in QUEUE if task["status"] == "queued")
                    return self._json(200, {"ok": True, "agents": len(AGENTS),
                                            "registry": REGISTRY_PATH,
                                            "tasks": len(TASKS), "active": active,
                                            "queued": queued, "limits": _limits(),
                                            "revision": REVISION,
                                            "update": update_status(CHECKOUT_ROOT)})
                return self._json(405, {"error": "method_not_allowed"})
            if path == "/v1/status":
                if method != "GET":
                    return self._json(405, {"error": "method_not_allowed"})
                return self._status()
            if path in ("/v1/inbox/peek", "/v1/inbox/claim", "/v1/inbox/ack", "/v1/inbox/release"):
                if method != "POST":
                    return self._json(405, {"error": "method_not_allowed"})
                error, body = self._read_json_body()
                if error:
                    return self._json(error, body)
                import delivery
                try:
                    result = delivery.request(self._team_store(), path.rsplit("/", 1)[1], body)
                except ValueError as exc:
                    return self._json(400, {"error": "invalid_request", "message": str(exc)})
                return self._json(409 if result.get("ok") is False else 200, result if result.get("ok") is not False else {"error": "stale_receipt"})
            if team_path:
                return self._team_route(method, path, principal, owner, query)
            if path in ("/v1/delegation/policy", "/v1/delegation/usage", "/v1/delegation/history", "/v1/delegation/proposals"):
                return self._delegation_route(method, path, parsed)
            if path in ("/v1/history/tasks", "/v1/history/usage", "/v1/history/conversations"):
                if method != "GET":
                    return self._json(405, {"error": "method_not_allowed"})
                try:
                    # Python 3.9 parse_qs(..., strict_parsing=True) rejects an empty query.
                    params = (parse_qs(parsed.query, keep_blank_values=True, strict_parsing=True)
                              if parsed.query else {})
                except ValueError:
                    return self._json(400, {"error": "invalid_request"})
                if any(len(values) != 1 for values in params.values()):
                    return self._json(400, {"error": "invalid_request"})
                filters = {key: values[0] for key, values in params.items()}
                try:
                    if path.endswith("/conversations"):
                        result = conversation_history.list_conversations(STATE_DIR, filters)
                    elif EXECUTION_HISTORY is None:
                        return self._json(503, {"error": "history_unavailable"})
                    elif path.endswith("/tasks"):
                        result = EXECUTION_HISTORY.tasks(filters)
                    else:
                        result = EXECUTION_HISTORY.usage(filters)
                except ValueError as exc:
                    return self._json(400, {"error": "invalid_request", "message": str(exc)})
                return self._json(200, result)
            if path == "/v1/agents":
                if method == "GET":
                    # Re-read the query with blank values kept, so "?tag=" names a tag no
                    # agent can carry instead of silently dropping the filter.
                    tags = parse_qs(parsed.query, keep_blank_values=True).get("tag")
                    listing = _agent_listing(tags)
                    if worker is not None:
                        with LOCK:
                            parent = TASKS.get(worker)
                            live = _worker_live(worker)
                            context = (parent["_scope_workspace"], parent["_scope_session"]) if live else None
                        if not live:
                            return self._json(401, {"error": "unauthorized"})
                        try:
                            policy = prefs.resolved(workspace=context[0], session_id=context[1], task_id=worker)
                        except (ValueError, OSError) as exc:
                            return self._json(400, {"error": "invalid_policy", "message": str(exc)})
                        with LOCK:
                            live = _worker_live(worker)
                            parent = TASKS.get(worker)
                            if live:
                                if parent.get("_policy"):
                                    policy = dict(policy or parent["_policy"])
                                    for key in ("concurrency", "maxTasks", "maxDepth", "timeoutMs"):
                                        policy[key] = min(policy[key], parent["_policy"][key])
                                listing = [entry for entry in listing
                                           if entry["id"] in AGENTS
                                           and _delegation_error(parent, AGENTS[entry["id"]], policy) is None]
                        if not live:
                            return self._json(401, {"error": "unauthorized"})
                    return self._json(200, {"agents": listing, "revision": REVISION})
                return self._json(405, {"error": "method_not_allowed"})
            if path == "/v1/doorway-tasks":
                if method == "POST":
                    return self._submit(doorway=True)
                return self._json(405, {"error": "method_not_allowed"})
            if path == "/v1/tasks":
                if method == "POST":
                    return self._submit()
                if method == "GET":
                    return self._list(query)
                return self._json(405, {"error": "method_not_allowed"})
            if path == "/v1/sessions":
                if method == "POST":
                    error, body = self._read_json_body()
                    if error:
                        return self._json(error, body)
                    if not isinstance(body, dict) or set(body) != {"name"}:
                        return self._json(400, {"error": "invalid_request"})
                    status, record = NAMED_SESSIONS.create(body["name"], _session_task_snapshot())
                    return self._json(status, record)
                if method == "GET":
                    names = parse_qs(parsed.query, keep_blank_values=True).get("name")
                    return self._json(200, NAMED_SESSIONS.list(names[0] if names else None,
                                                               _session_task_snapshot()))
                return self._json(405, {"error": "method_not_allowed"})
            match = re.fullmatch(r"/v1/sessions/([^/]+)/rename", path)
            if match:
                if method != "POST":
                    return self._json(405, {"error": "method_not_allowed"})
                error, body = self._read_json_body()
                if error:
                    return self._json(error, body)
                if not isinstance(body, dict) or set(body) != {"name"}:
                    return self._json(400, {"error": "invalid_request"})
                status, record = NAMED_SESSIONS.rename(match.group(1), body["name"],
                                                       _session_task_snapshot())
                return self._json(status, record)
            if path == "/v1/pressure":
                if method == "GET":
                    return self._json(200, pressure.snapshot())
                return self._json(405, {"error": "method_not_allowed"})
            if path == "/v1/pressure/kill":
                if method == "POST":
                    return self._kill_workflows()
                return self._json(405, {"error": "method_not_allowed"})
            if path == "/v1/workflows":
                if method == "POST":
                    return self._submit_workflow()
                if method == "GET":
                    return self._list_workflows(query)
                return self._json(405, {"error": "method_not_allowed"})
            # Checked before the :id pattern below, which would match "events" as a run id.
            if path == "/v1/workflows/events":
                if method == "GET":
                    return self._workflow_events(query)
                return self._json(405, {"error": "method_not_allowed"})
            if path == "/v1/admin/reload":
                if method == "POST":
                    return self._reload()
                return self._json(405, {"error": "method_not_allowed"})
            if path == "/v1/admin/update/state":
                # Loopback only: this is the persisted activation barrier the
                # updater verifies beyond a mere ok:true or a revision.
                if not is_loopback(self.client_address[0]):
                    return self._json(403, {"error": "forbidden"})
                if method == "GET":
                    with LOCK:
                        return self._json(200, {
                            "admissionClosed": UPDATE_BARRIER is not None,
                            "barrier": UPDATE_BARRIER})
                if method == "POST":
                    # The shape safe_update._refresh_barrier() probes after the
                    # journal finished: re-read the private barrier state, so a
                    # finished activation reopens admission on the live relay.
                    with LOCK:
                        _load_update_barrier()
                        return self._json(200, {
                            "admissionClosed": UPDATE_BARRIER is not None,
                            "barrier": UPDATE_BARRIER})
                return self._json(405, {"error": "method_not_allowed"})
            if path == "/v1/admin/update/drain":
                # Loopback only: the drain body carries the capability that
                # reopens admission, and it is of use only to the local updater.
                if not is_loopback(self.client_address[0]):
                    return self._json(403, {"error": "forbidden"})
                if method == "POST":
                    error, body = self._read_json_body()
                    if error:
                        return self._json(error, body)
                    return self._json(*_drain_acquire(body))
                if method == "GET":
                    # parse_qs wraps each value; the drain query is flat.
                    scalar = {key: values[0] for key, values in query.items() if values}
                    params, problem = _drain_request_params(query=scalar)
                    if problem:
                        return self._json(400, problem)
                    return self._json(*_drain_status(*params))
                if method == "DELETE":
                    error, body = self._read_json_body()
                    if error:
                        return self._json(error, body)
                    params, problem = _drain_request_params(body)
                    if problem:
                        return self._json(400, problem)
                    return self._json(*_drain_release(*params))
                return self._json(405, {"error": "method_not_allowed"})
            match = re.fullmatch(r"/v1/workflows/([^/]+)/resume", path)
            if match:
                if method == "POST":
                    return self._resume_workflow(match.group(1))
                return self._json(405, {"error": "method_not_allowed"})
            match = re.fullmatch(r"/v1/workflows/([^/]+)", path)
            if match:
                workflow_id = match.group(1)
                if method == "GET":
                    return self._get_workflow(workflow_id, query)
                if method == "DELETE":
                    return self._delete_workflow(workflow_id)
                return self._json(405, {"error": "method_not_allowed"})
            match = re.fullmatch(r"/v1/tasks/([^/]+)", path)
            if match:
                task_id = match.group(1)
                if method == "GET":
                    return self._get_task(task_id, query)
                if method == "DELETE":
                    return self._cancel(TASKS.get(task_id), worker)
                return self._json(405, {"error": "method_not_allowed"})
            return self._json(404, {"error": "not_found"})
        except Exception as exc:  # noqa: BLE001 - never leak a stack trace to the client
            self._json(500, {"error": "request_failed", "message": str(exc)})

    def _status(self):
        # Snapshot only: opening the team store here can trigger recovery and start work.
        with LOCK:
            snapshot = {"agents": len(AGENTS), "tasks": len(TASKS),
                        "workflows": WORKFLOW_ENGINE.count(), "active": ACTIVE,
                        "queued": sum(task["status"] == "queued" for task in QUEUE)}
            team_store = TEAM_STORE
        snapshot["sessions"] = NAMED_SESSIONS.count()
        if team_store is None:
            snapshot["teams"] = None if (Path(STATE_DIR) / "teams.sqlite3").exists() else 0
        else:
            try:
                snapshot["teams"] = team_store.count_runs()
            except (sqlite3.Error, OSError):
                snapshot["teams"] = None
        return self._json(200, snapshot)

    def _authorized(self):
        if not TOKEN:
            return False  # never authorize against an unset token
        header = self.headers.get("authorization") or ""
        scheme, _, supplied = header.partition(" ")
        return scheme.lower() == "bearer" and hmac.compare_digest(
            supplied.strip().encode("utf-8"), TOKEN.encode("utf-8"))

    def _worker_principal(self):
        header = self.headers.get("authorization") or ""
        scheme, _, supplied = header.partition(" ")
        if scheme.lower() != "bearer" or not supplied.strip():
            return None
        key = hashlib.sha256(supplied.strip().encode("utf-8")).hexdigest()
        with LOCK:
            task_id = WORKER_CREDENTIALS.get(key)
            return task_id if task_id and _worker_live(task_id) else None

    def _team_principal(self):
        header = self.headers.get("authorization") or ""
        scheme, _, supplied = header.partition(" ")
        if scheme.lower() != "bearer" or not supplied.strip():
            return None
        key = hashlib.sha256(supplied.strip().encode("utf-8")).hexdigest()
        with TEAM_CREDENTIALS_LOCK:
            return TEAM_CREDENTIALS.get(key)

    def _team_store(self):
        global TEAM_STORE, TEAM_STATE_LOCK, TEAM_RECONCILER_STARTED, TEAM_RECOVERY_DONE
        with LOCK:
            if TEAM_STORE is None:
                from teams import TeamStore
                STATE_DIR.mkdir(parents=True, exist_ok=True, mode=0o700)
                try:
                    TEAM_STATE_LOCK = team_git.acquire(
                        STATE_DIR / "teams.lock", 0,
                        "another relay already serves this state directory")
                except team_git.LockTimeout as exc:
                    raise TeamError(409, "state_dir_locked", str(exc)) from exc
                try:
                    TEAM_STORE = TeamStore(STATE_DIR / "teams.sqlite3")
                except BaseException:
                    team_git.release(TEAM_STATE_LOCK)
                    TEAM_STATE_LOCK = None
                    raise
            if not TEAM_RECONCILER_STARTED:
                if not TEAM_RECOVERY_DONE:
                    executor = _team_executor(TEAM_STORE)
                    for existing in TEAM_STORE.list_runs():
                        executor.recover(existing["id"])
                    TEAM_RECOVERY_DONE = True
                threading.Thread(target=_team_reconcile_loop, name="team-reconcile", daemon=True).start()
                TEAM_RECONCILER_STARTED = True
            return TEAM_STORE

    def _board_file(self, path):
        if path == "/board":
            self.send_response(301)
            self.send_header("location", "/board/")
            self.send_header("cache-control", "no-store")
            self.send_header("content-length", "0")
            self.end_headers()
            return
        names = {"/board/": "index.html",
                 "/board/index.html": "index.html", "/board/board.css": "board.css",
                 "/board/board.js": "board.js"}
        name = names.get(path)
        if name is None:
            return self._json(404, {"error": "not_found"})
        target = Path(__file__).resolve().parents[1] / "rust/relay/src/web/board" / name
        try:
            body = target.read_bytes()
        except FileNotFoundError:
            return self._json(404, {"error": "not_found"})
        content_type = "text/html; charset=utf-8" if name.endswith(".html") else (
            "text/css; charset=utf-8" if name.endswith(".css") else "text/javascript; charset=utf-8")
        self.send_response(200)
        self.send_header("content-type", content_type)
        self.send_header("cache-control", "no-store")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _team_route(self, method, path, principal, owner, query=None):
        try:
            store = self._team_store()
        except TeamError as error:
            return self._team_error(error)
        if path == "/v1/teams":
            if method == "GET":
                if not owner:
                    return self._json(403, {"error": "forbidden"})
                return self._json(200, {"teams": store.list_runs()})
            if method != "POST":
                return self._json(405, {"error": "method_not_allowed"})
            if not owner:
                return self._json(403, {"error": "forbidden"})
            error, body = self._read_json_body()
            if error:
                return self._json(error, body)
            participants = body.get("participants")
            if not isinstance(body.get("objective"), str) or not body["objective"].strip() or not isinstance(participants, list):
                return self._json(400, {"error": "invalid_request", "message": "objective and participants are required"})
            normalized = []
            seen = set()
            for item in participants:
                if not isinstance(item, dict) or not isinstance(item.get("id"), str):
                    return self._json(400, {"error": "invalid_participant"})
                agent_id = item.get("agentId", item["id"])
                if not isinstance(agent_id, str):
                    return self._json(400, {"error": "invalid_participant"})
                if agent_id not in AGENTS:
                    return self._json(400, {"error": "unknown_agent", "agentId": agent_id})
                participant_id = item["id"]
                if participant_id == "lead" or participant_id in seen:
                    return self._json(400, {"error": "duplicate_participant", "participantId": participant_id})
                seen.add(participant_id)
                agent = AGENTS[agent_id]
                agent_roles = agent.get("roles") or []
                explicit = "role" in item
                role = item.get("role", agent_roles[0] if agent_roles else "worker")
                if not isinstance(role, str) or not role.strip() or role == "lead":
                    return self._json(400, {"error": "invalid_role"})
                resolution = _team_role_for(
                    agent_id, role,
                    allow_unresolved=not REGISTRY_ROLES or (not explicit and not agent_roles))
                if resolution.get("error"):
                    code, message = resolution["error"]
                    return self._json(400, {"error": code, "message": message})
                normalized.append({"id": participant_id, "agentId": agent_id,
                                   "role": role,
                                   "harness": agent.get("type"), "model": agent.get("model")})
            try:
                run = store.create_run(body["objective"], "lead", normalized, body.get("limits"))
                return self._json(201, {"team": run})
            except TeamError as error:
                return self._team_error(error)
        question_match = re.fullmatch(r"/v1/teams/([^/]+)/questions/([^/]+)", path)
        question_id = question_match.group(2) if question_match else None
        match = question_match or re.fullmatch(r"/v1/teams/([^/]+)(?:/([a-z]+))?", path)
        if not match:
            return self._json(404, {"error": "not_found"})
        run_id = match.group(1)
        action = "question_answer" if question_id else (match.group(2) if len(match.groups()) > 1 else None)
        try:
            run = store.get_run(run_id)
        except TeamError as error:
            return self._team_error(error)
        if not owner and (principal is None or principal[0] != run_id):
            return self._json(403, {"error": "forbidden"})
        if action == "requests":
            return self._json(400, NATIVE_REQUESTS_ONLY)
        scope = principal[2] if principal is not None and len(principal) > 2 else "participant"
        # The dispatch prompt tells a clipped participant to re-read its assignment through
        # get_team, which is a plain GET on this route; _team_view already narrows that view to
        # the participant's own assignments, attempts, events and inbox.
        if (not owner and scope == "read_only"
                and action not in ("inbox", "ack", "messages")
                and not (action is None and method == "GET")):
            return self._json(403, {
                "error": "read_only_scope",
                "message": "A read-only team task may reach only its own team view, team "
                           "messages, its inbox, and acknowledgment"})
        if action is None:
            if method != "GET":
                return self._json(405, {"error": "method_not_allowed"})
            _refresh_team_run(store, run_id)
            run = store.get_run(run_id)
            return self._json(200, {"team": _team_view(store, run_id, principal, owner)})
        if action == "credentials":
            if method != "POST":
                return self._json(405, {"error": "method_not_allowed"})
            if not owner:
                return self._json(403, {"error": "forbidden"})
            error, body = self._read_json_body()
            if error:
                return self._json(error, body)
            participant_id = body.get("participantId")
            if not isinstance(participant_id, str) or participant_id not in {p["id"] for p in run["participants"]}:
                return self._json(400, {"error": "invalid_participant"})
            if participant_id == run["lead"]:
                return self._json(400, {"error": "invalid_participant"})
            # Minting is a replacement: any earlier credential for this participant
            # stops working, so a leaked token does not outlive its rotation.
            token = secrets.token_urlsafe(32)
            with TEAM_CREDENTIALS_LOCK:
                for key, scope in list(TEAM_CREDENTIALS.items()):
                    if scope[:2] == (run_id, participant_id):
                        TEAM_CREDENTIALS.pop(key, None)
                TEAM_CREDENTIALS[hashlib.sha256(token.encode("utf-8")).hexdigest()] = (
                    run_id, participant_id, "participant")
            return self._json(201, {"participantId": participant_id, "token": token})
        if action in ("attempts", "inbox", "summary", "questions", "artifacts") and method == "GET":
            view = _team_view(store, run_id, principal, owner)
            if action == "attempts":
                return self._json(200, {"attempts": view["attempts"]})
            if action == "inbox":
                unread = (query or {}).get("unreadOnly", ["false"])[0]
                if unread not in ("true", "false"):
                    return self._json(400, {"error": "invalid_unread_only"})
                recipient = "lead" if owner else principal[1]
                return self._json(200, {"events": store.list_inbox(run_id, recipient, unread == "true")})
            if action == "summary":
                return self._json(200, {"summary": view["summary"]})
            if action == "questions":
                return self._json(200, {"questions": view["questions"]})
            if action == "artifacts":
                return self._json(200, {"artifacts": view["artifacts"]})
        if action in ("assignments", "phase", "close", "reopen", "dispatch", "resume", "summary", "artifacts", "history", "question_answer") and not owner:
            return self._json(403, {"error": "forbidden"})
        if method != "POST":
            return self._json(405, {"error": "method_not_allowed"})
        error, body = self._read_json_body()
        if error:
            return self._json(error, body)
        actor = "lead" if owner else principal[1]
        try:
            if action == "assignments":
                participant_id = body.get("participantId")
                if (not isinstance(participant_id, str)
                        or participant_id not in {p["id"] for p in run["participants"]}
                        or not isinstance(body.get("assignment"), str)
                        or not isinstance(body.get("dependencies", []), list)
                        or body.get("purpose", "implementation") not in ("research", "prototype", "implementation", "review")
                        or any(not isinstance(value, str) for value in body.get("dependencies", []))):
                    return self._json(400, {"error": "invalid_request"})
                store.assign(run_id, actor, participant_id, body["assignment"],
                             body.get("dependencies"), body.get("purpose", "implementation"))
            elif action == "dispatch":
                assignment_id, request_id = body.get("assignmentId"), body.get("requestId")
                if not isinstance(assignment_id, str) or (request_id is not None and not isinstance(request_id, str)):
                    return self._json(400, {"error": "invalid_request"})
                assignment = next((item for item in run["assignments"] if item["id"] == assignment_id), None)
                if assignment is None:
                    return self._json(404, {"error": "assignment_not_found"})
                provenance = None
                if body.get("sourceRepo") is not None or body.get("baseCommit") is not None:
                    provenance = {"source_repo": body.get("sourceRepo"),
                                  "base_commit": body.get("baseCommit")}
                try:
                    attempt = _team_dispatch_callback(store, run_id, assignment_id, request_id, provenance)
                except TeamExecutionError as exc:
                    return self._json(exc.status, {"error": exc.code, "message": exc.message})
                return self._json(202 if attempt.get("status") in ("queued", "running", "preparing") else 200,
                                  {"attempt": attempt})
            elif action == "resume":
                assignment_id = body.get("assignmentId")
                if not isinstance(assignment_id, str):
                    return self._json(400, {"error": "invalid_request"})
                try:
                    result = _team_resume(store, run_id, assignment_id)
                except TeamExecutionError as exc:
                    return self._json(exc.status, {"error": exc.code, "message": exc.message})
                return self._json(202, result)
            elif action == "ack":
                event_id = body.get("eventId")
                if not isinstance(event_id, str):
                    return self._json(400, {"error": "invalid_request"})
                recipient = "lead" if owner else principal[1]
                acknowledged = store.acknowledge_delivery(run_id, recipient, event_id)
                return self._json(200, {"eventId": event_id, "acknowledged": acknowledged})
            elif action == "summary":
                if not isinstance(body.get("summary"), str):
                    return self._json(400, {"error": "invalid_request"})
                store.set_lead_summary(run_id, actor, body["summary"])
            elif action == "artifacts":
                if any(not isinstance(body.get(key), str) for key in ("kind", "title", "uri")):
                    return self._json(400, {"error": "invalid_request"})
                store.add_artifact(run_id, actor, body["kind"], body["title"], body["uri"])
            elif action == "questions":
                question = body.get("question")
                if not isinstance(question, str):
                    return self._json(400, {"error": "invalid_request"})
                store.ask_user_question(run_id, actor, question)
            elif action == "question_answer":
                answer = body.get("answer")
                if not isinstance(answer, str):
                    return self._json(400, {"error": "invalid_request"})
                store.resolve_user_question(run_id, actor, question_id, answer)
            elif action == "history":
                try:
                    result = export_run_history(store, run_id, STATE_DIR / "team-history", TRUSTED_GIT)
                    return self._json(200, result)
                except TeamHistoryError as exc:
                    return self._json(500, {"error": "history_export_failed", "message": str(exc)})
            elif action == "messages":
                if body.get("requestKind") is not None or body.get("replyTo") is not None:
                    return self._json(400, NATIVE_REQUESTS_ONLY)
                optional_text = (body.get("threadId"), body.get("assignmentId"))
                if (not isinstance(body.get("recipientId"), str) or not isinstance(body.get("body"), str)
                        or any(value is not None and not isinstance(value, str) for value in optional_text)):
                    return self._json(400, {"error": "invalid_request"})
                store.post_message(run_id, actor, body.get("recipientId"), body.get("body"),
                                   body.get("threadId"), body.get("assignmentId"), body.get("kind", "message"))
                wake = _wake_team(store, run_id, body.get("recipientId"))
                if not owner:
                    # An attempt carries the worker's prompt and result; a
                    # participant may only see its own, as in `_team_view`.
                    wake = [{key: value for key, value in result.items() if key != "attempt"}
                            for result in wake]
                return self._json(200, {"ok": True, "wake": wake,
                                        "team": _team_view(store, run_id, principal, owner)})
            elif action == "conclusions":
                if (any(not isinstance(body.get(key), str) for key in ("threadId", "summary", "rationale"))
                        or (body.get("action") is not None and not isinstance(body.get("action"), str))
                        or not isinstance(body.get("needsLead", False), bool)):
                    return self._json(400, {"error": "invalid_request"})
                store.conclude(run_id, actor, body.get("threadId"), body.get("summary"),
                               body.get("rationale"), body.get("action"), body.get("needsLead", False))
            elif action == "phase":
                if (not isinstance(body.get("phase"), str)
                        or (body.get("spec") is not None and not isinstance(body.get("spec"), str))
                        or not isinstance(body.get("approved", False), bool)):
                    return self._json(400, {"error": "invalid_request"})
                store.set_phase(run_id, actor, body.get("phase"), body.get("spec"), body.get("approved", False))
            elif action == "close":
                if body.get("summary") is not None and not isinstance(body.get("summary"), str):
                    return self._json(400, {"error": "invalid_request"})
                store.close_run(run_id, actor, body.get("summary"))
                _revoke_run_credentials(run_id)
            elif action == "reopen":
                if (not isinstance(body.get("phase"), str)
                        or (body.get("summary") is not None and not isinstance(body.get("summary"), str))):
                    return self._json(400, {"error": "invalid_request"})
                store.reopen_run(run_id, actor, body["phase"], body.get("summary"))
            else:
                return self._json(404, {"error": "not_found"})
            return self._json(200, {"ok": True, "team": _team_view(store, run_id, principal, owner)})
        except TeamError as error:
            return self._team_error(error)

    def _team_error(self, error):
        return self._json(error.status, {"error": error.code, "message": error.message})

    def _submit(self, doorway=False):
        error, payload = self._read_json_body()
        if error:
            return self._json(error, payload)
        status, body = _create_task(payload, _doorway=doorway, _worker_id=self._worker_id)
        wait_ms = payload.get("waitMs")
        if status == 202 and wait_ms:
            # _create_task validated the wait before it created the task, so a submission that
            # reaches here carries a valid one: block on it the way GET /v1/tasks/:id?waitMs=
            # does, instead of answering queued and leaving the caller to poll.
            _drain()
            task = _wait_for_terminal(body["id"], wait_ms)
            if task is None:
                # The store drops terminal tasks once retention expires or a submission needs the
                # room, so a wait can outlive the record it waited on. Answer as GET /v1/tasks/:id
                # does instead of building a copy of a task that is gone.
                return self._json(404, {"error": "unknown_task"})
            result = visible(task)
            if result["status"] in ("queued", "running"):
                # Judge the copy, not the live task: it may finish between the wait and this
                # check, exactly as the long poll on GET does.
                result.update(waitExpired=True, waitedMs=wait_ms,
                              hint="The wait expired before the task finished. Call wait_task "
                                   "again with the same taskId, or repeat this request.")
            return self._json(200, result)
        self._json(status, body)
        if status == 202:
            _drain()

    def _read_json_body(self, document=True):
        """Read and parse the request body, consuming it so the connection stays in sync.

        Returns ``(error_status, error_body)`` on failure and ``(None, body)`` on success, so
        every caller that asks for a document sends exactly one response. Pass
        ``document=False`` for a route that takes no document (``_kill_workflows`` and
        ``_resume_workflow``): the body is read and dropped, so only its framing matters and
        any valid JSON is accepted, with ``None`` returned in place of the payload. Those two
        callers discard every failure tuple, so a malformed or oversized body is answered with
        the route's own response rather than this one.
        """
        if document:
            content_type = (self.headers.get("content-type") or "").split(";")[0].strip().lower()
            if content_type != "application/json":
                self.close_connection = True
                return 415, {"error": "unsupported_media_type",
                             "message": "content-type must be application/json"}
        length_header = self.headers.get("content-length")
        length = int(length_header) if length_header and length_header.isdigit() else 0
        if length > MAX_BODY:
            self.close_connection = True
            return 413, {"error": "request_failed", "message": "body too large"}
        raw = self.rfile.read(length) if length else b""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except ValueError:
            return 400, {"error": "invalid_json"}
        if not document:
            return None, None
        if not isinstance(body, dict):
            return 400, {"error": "invalid_request"}
        return None, body

    def _get_task(self, task_id, query):
        include_input = query.get("includeInput", ["false"])[0]
        if include_input not in ("true", "false"):
            return self._json(400, {"error": "invalid_include_input",
                                    "message": "includeInput must be true or false"})
        wait_raw = query.get("waitMs", [None])[0]
        wait_ms = None
        if wait_raw is None:
            task = TASKS.get(task_id)
        else:
            try:
                wait_ms = int(wait_raw)
            except ValueError:
                wait_ms = 0
            if not _is_valid_wait(wait_ms):
                return self._json(400, _invalid_wait())
            task = _wait_for_terminal(task_id, wait_ms)
        if task is None:
            return self._json(404, {"error": "unknown_task"})
        result = visible(task, include_input == "true")
        if wait_ms is not None and result["status"] in ("queued", "running"):
            # Say that the wait ended, so a caller need not compare status strings. Judge the
            # copy, not the live task: the task may finish between the wait and this check.
            result.update(waitExpired=True, waitedMs=wait_ms,
                          hint="The wait expired before the task finished. Call wait_task again "
                               "with the same taskId, or repeat this request.")
        return self._json(200, result)

    def _list(self, query):
        session_id = query.get("sessionId", [None])[0]
        status = query.get("status", [None])[0]
        if session_id is not None and not _valid(session_id):
            return self._json(400, {"error": "invalid_session_id"})
        if status is not None and status not in STATUSES:
            return self._json(400, {"error": "invalid_status"})
        limit = 100
        limit_raw = query.get("limit", [None])[0]
        if limit_raw is not None:
            try:
                limit = int(limit_raw)
            except ValueError:
                return self._json(400, {"error": "invalid_limit"})
            if limit <= 0:
                return self._json(400, {"error": "invalid_limit"})
        limit = min(limit, MAX_TASKS)
        return self._json(200, {"tasks": _list_tasks(session_id, status, limit, self._worker_id)})

    def _submit_workflow(self):
        error, spec = self._read_json_body()
        if error:
            return self._json(error, spec)
        # The engine asks this only when the submission would create a new run, so replaying a
        # requestId still returns the run that exists rather than a refusal that loses its id.
        status, body = WORKFLOW_ENGINE.submit(
            spec, refusal=lambda: pressure.should_refuse(pressure.snapshot()))
        self._json(status, body)

    def _kill_workflows(self):
        """The kill button: stop every active run now, keeping each journal for a resume."""
        # Consume any body so a keep-alive connection stays in sync; the button takes no input.
        self._read_json_body(document=False)
        reading = pressure.snapshot()
        detail = f" ({'; '.join(reading['reasons'])})" if reading["reasons"] else ""
        # Say that a human asked, not that the guard fired: the verdict here may be only ok.
        reason = (f"device_pressure: stopped on request while the verdict was "
                  f"{reading['verdict']}{detail}")
        killed = WORKFLOW_ENGINE.kill_all(reason)
        self._json(200, {"killed": killed, "reason": reason, "pressure": reading})

    def _list_workflows(self, query):
        session_id = query.get("sessionId", [None])[0]
        status = query.get("status", [None])[0]
        if session_id is not None and not _valid(session_id):
            return self._json(400, {"error": "invalid_session_id"})
        if status is not None and status not in WORKFLOW_STATUSES:
            return self._json(400, {"error": "invalid_status"})
        limit = 100
        limit_raw = query.get("limit", [None])[0]
        if limit_raw is not None:
            try:
                limit = int(limit_raw)
            except ValueError:
                return self._json(400, {"error": "invalid_limit"})
            if limit <= 0:
                return self._json(400, {"error": "invalid_limit"})
        limit = min(limit, MAX_TASKS)
        return self._json(200, {"workflows": WORKFLOW_ENGINE.list(session_id, status, limit)})

    def _workflow_events(self, query):
        """One ordered change feed per session: step and run status changes, oldest first."""
        session_id = query.get("sessionId", [None])[0]
        if session_id is None or not _valid(session_id):
            return self._json(400, {"error": "invalid_session_id"})
        after_raw = query.get("after", [None])[0]
        after = 0
        if after_raw is not None:
            try:
                after = int(after_raw)
            except ValueError:
                after = -1
            if after < 0:
                return self._json(400, {"error": "invalid_after",
                                        "message": "after must be a non-negative integer"})
        wait_raw = query.get("waitMs", [None])[0]
        wait_ms = 0
        if wait_raw is not None:
            try:
                wait_ms = int(wait_raw)
            except ValueError:
                return self._json(400, _invalid_wait())
            if not _is_valid_wait(wait_ms):
                return self._json(400, _invalid_wait())
        return self._json(200, {"events": WORKFLOW_ENGINE.wait_events(session_id, after, wait_ms)})

    def _get_workflow(self, workflow_id, query):
        view_name = query.get("view", [None])[0]
        if view_name is not None and view_name != "summary":
            return self._json(400, {"error": "invalid_view",
                                    "message": "view must be summary"})
        step_id = query.get("step", [None])[0]
        if step_id is not None and not STEP_ID_RE.fullmatch(step_id):
            return self._json(400, {"error": "invalid_step",
                                    "message": "step must match [A-Za-z0-9_.~-] and be at "
                                               "most 128 characters"})
        wait_raw = query.get("waitMs", [None])[0]
        if wait_raw is None:
            return self._workflow_response(workflow_id, view_name, step_id)
        try:
            wait_ms = int(wait_raw)
        except ValueError:
            return self._json(400, _invalid_wait())
        if not _is_valid_wait(wait_ms):
            return self._json(400, _invalid_wait())
        if step_id is not None and WORKFLOW_ENGINE.public(
                workflow_id, detail=False, step=step_id) is None:
            return self._workflow_missing(workflow_id, step_id)
        if WORKFLOW_ENGINE.wait(workflow_id, wait_ms) is None:
            return self._workflow_not_found(workflow_id)
        view = WORKFLOW_ENGINE.public(workflow_id, detail=True, view=view_name, step=step_id)
        if view is None:
            return self._workflow_missing(workflow_id, step_id)
        if view["status"] in ("queued", "running"):
            # Say that the wait ended, so a caller need not compare status strings.
            view.update(waitExpired=True, waitedMs=wait_ms,
                        hint="The wait expired before the run finished. Call get_workflow again "
                             "with the same workflowId, or repeat this request.")
        return self._json(200, view)

    def _workflow_response(self, workflow_id, view_name=None, step_id=None):
        view = WORKFLOW_ENGINE.public(workflow_id, detail=True, view=view_name, step=step_id)
        if view is None:
            return self._workflow_missing(workflow_id, step_id)
        return self._json(200, view)

    def _workflow_missing(self, workflow_id, step_id=None):
        """A view the engine could not build: the run, or the named step of a live run."""
        if step_id is not None and WORKFLOW_ENGINE.get(workflow_id) is not None:
            return self._json(404, {"error": "unknown_step",
                                    "message": f"No step {step_id} in this run"})
        return self._workflow_not_found(workflow_id)

    def _workflow_not_found(self, workflow_id):
        if WORKFLOW_ENGINE.journaled(workflow_id):
            return self._json(404, {
                "error": "unknown_workflow",
                "message": f"The run is not active; POST /v1/workflows/{workflow_id}/resume"
                           f" to continue it from its journal"})
        return self._json(404, {"error": "unknown_workflow"})

    def _delete_workflow(self, workflow_id):
        view = WORKFLOW_ENGINE.cancel(workflow_id)
        if view is None:
            return self._workflow_not_found(workflow_id)
        self._json(200, view)
        _drain()

    def _resume_workflow(self, workflow_id):
        # Resume takes no document, but the body is still read so a keep-alive connection
        # stays in sync for the next request on it.
        self._read_json_body(document=False)
        status, body = WORKFLOW_ENGINE.resume(workflow_id)
        self._json(status, body)

    def _reload(self):
        if not is_loopback(self.client_address[0]):
            return self._json(403, {"error": "forbidden"})
        try:
            path = reload_registry()
        except (OSError, ValueError) as exc:
            return self._json(400, {"error": "configuration_error", "message": str(exc)})
        return self._json(200, {"ok": True, "agents": len(AGENTS), "registry": str(path)})

    def _cancel(self, task, worker=None):
        with LOCK:
            live = worker is None or _worker_live(worker)
            allowed = task is not None and (worker is None or task.get("parentTaskId") == worker)
            if live and allowed:
                cancel_task(task)
                result = visible(task)
        if not live:
            return self._json(401, {"error": "unauthorized"})
        if not allowed:
            return self._json(404, {"error": "unknown_task"})
        self._json(200, result)
        _drain()


def _shutdown(signum, _frame):
    global SHUTTING_DOWN
    if SHUTTING_DOWN:
        return
    SHUTTING_DOWN = True
    with LOCK:
        running = [task for task in TASKS.values() if task["status"] == "running"]
    if running:
        name = "SIGTERM" if signum == signal.SIGTERM else "SIGINT"
        ids = ", ".join(task["id"] for task in running)
        _log(f"Received {name}; cancelling {len(running)} running task(s) ({ids})")
    for task in running:
        _terminate_task(task)
    time.sleep(1.5 if running else 0)
    os._exit(0)


def _reload_signal(_signum, _frame):
    try:
        path = reload_registry()
    except (OSError, ValueError) as exc:
        _log(f"Configuration error: {exc}", err=True)
        return
    _log(f"Reloaded registry from {path} ({len(AGENTS)} agents)")


def _lock_history():
    """Hold an exclusive process lock for the ledger throughout the server lifetime."""
    STATE_DIR.mkdir(parents=True, exist_ok=True, mode=0o700)
    handle = open(STATE_DIR / "executions.lock", "a+b")
    try:
        if os.name == "nt":
            import msvcrt
            handle.seek(0)
            if not handle.read(1):
                handle.write(b"0")
                handle.flush()
            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        handle.close()
        raise
    return handle


def main():
    global AGENTS, REGISTRY_ROLES, REGISTRY_PATH, REVISION, TOKEN, EXECUTION_HISTORY
    if not is_loopback(HOST) and not ALLOW_NON_LOOPBACK:
        _log(f"error: refusing to listen on non-loopback address {HOST}: the relay has no TLS and "
             "is a single-user local service. Put it behind an authenticated HTTPS proxy and set "
             "AGENT_RELAY_UNSAFE_ALLOW_NON_LOOPBACK=1 to accept the risk.", err=True)
        return 1
    path = config_path()
    try:
        AGENTS, REGISTRY_ROLES = load_registry(str(path), with_roles=True)
        REGISTRY_PATH = str(path)
    except (OSError, ValueError) as exc:
        _log(f"Configuration error: {exc}", err=True)
        return 1
    REVISION = deployed_revision(CHECKOUT_ROOT)
    _load_update_barrier()
    if TASK_RETENTION_MS:
        threading.Thread(target=_purge_periodically, daemon=True).start()
    if PRESSURE_GUARD:
        threading.Thread(target=_pressure_guard, daemon=True).start()
    signal.signal(signal.SIGTERM, _shutdown)
    signal.signal(signal.SIGINT, _shutdown)
    if hasattr(signal, "SIGHUP"):
        signal.signal(signal.SIGHUP, _reload_signal)
    try:
        server = RelayHTTPServer((HOST, PORT), Handler)
    except OSError as exc:
        if exc.errno == errno.EADDRINUSE:
            _log(f"error: port {PORT} is in use (another relay?); set A2A_RELAY_PORT", err=True)
            return 1
        _log(f"error: {exc}", err=True)
        return 1
    server.daemon_threads = True
    try:
        TOKEN = load_token()
    except (OSError, ValueError) as exc:
        server.server_close()
        _log(f"error: cannot load the API token: {exc}", err=True)
        return 1
    try:
        history_lock = _lock_history()
        EXECUTION_HISTORY = execution_history.ExecutionHistory(STATE_DIR / "executions.sqlite3")
        EXECUTION_HISTORY.recover()
    except (OSError, sqlite3.Error, ValueError) as exc:
        server.server_close()
        _log(f"error: cannot initialize execution history: {exc}", err=True)
        return 1
    if not is_loopback(HOST):
        _log(f"WARNING: listening on non-loopback address {HOST} without TLS; anyone who can "
             "reach it and obtain the token can run your coding agents.", err=True)
    _log(f"agent-relay listening at http://{HOST}:{PORT} (registry: {path})")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        EXECUTION_HISTORY.close()
        history_lock.close()
        EXECUTION_HISTORY = None
    return 0


if __name__ == "__main__":
    sys.exit(main())
