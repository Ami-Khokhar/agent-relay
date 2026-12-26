"""Provision isolated, local Git worktrees for team participants editing code."""
import hashlib
import os
import re
from contextlib import contextmanager
from pathlib import Path

import team_git


_TIMEOUT = 20
_REVISION = re.compile(r"^(?:[0-9a-fA-F]{40}|[0-9a-fA-F]{64})$")
# The checkpoint guard refuses a commit that changes a known secret path. It is a
# filename check, not a content scan; the prompt also forbids committing secrets.
_UNSAFE_PATHS = (".env", ".env.local", ".claude/settings.json", ".codex/config.toml")
_UNSAFE_DIRS = ("secrets",)
_UNSAFE_SUFFIXES = (".pem", ".key", ".p12", ".pfx")
_ENV_TEMPLATES = (".env.example", ".env.sample", ".env.template")


class WorktreeError(RuntimeError):
    """A safe team worktree could not be provisioned."""


def _git(git_path, cwd, *args, allow=(0,), hooks_path=None):
    if team_git.executable(git_path) is None:
        raise WorktreeError("git_path must be an absolute path to an executable git")
    try:
        result = team_git.run(git_path, cwd, *args, timeout=_TIMEOUT,
                              allow=allow, hooks_path=hooks_path)
    except team_git.GitCommandError as exc:
        if exc.code is None:
            raise WorktreeError("git worktree operation failed: {}".format(exc.detail)) from exc
        raise WorktreeError("git {} failed ({}): {}".format(exc.command, exc.code, exc.detail)) from exc
    return result.returncode, result.stdout.decode("utf-8", "replace").strip()


def _digest(value):
    return hashlib.sha256(value.encode("utf-8")).hexdigest()[:20]


def _owned_path(state_dir, run_id, participant_id, revision=1):
    base = Path(state_dir) / "worktrees" / _digest(run_id)
    key = _digest(participant_id)
    return base / key if revision == 1 else base / "{}-r{}".format(key, revision)


def _branch_name(run_id, participant_id, revision=1):
    branch = "relay/team/{}/{}".format(_digest(run_id), _digest(participant_id))
    # A ref cannot be both a file and a directory, so a resumed branch is a sibling of
    # the first one, not a child path under it.
    return branch if revision == 1 else "{}-r{}".format(branch, revision)


def _unsafe_path(path):
    normalized = path.replace("\\", "/").strip("/")
    basename = normalized.rsplit("/", 1)[-1]
    if normalized in _UNSAFE_PATHS:
        return True
    if basename == ".env" or (basename.startswith(".env.") and basename not in _ENV_TEMPLATES):
        return True
    parts = normalized.split("/")
    if any(part in _UNSAFE_DIRS for part in parts[:-1]):
        return True
    return normalized.endswith(_UNSAFE_SUFFIXES)


@contextmanager
def _lock(state_dir):
    lock = Path(state_dir) / ".team-worktrees.lock"
    try:
        with team_git.exclusive_lock(lock, _TIMEOUT, "timed out waiting for team worktree lock"):
            yield
    except team_git.LockTimeout as exc:
        raise WorktreeError(str(exc)) from exc


def _common_dir(git_path, repo, hooks_path):
    _, raw = _git(git_path, repo, "rev-parse", "--git-common-dir", hooks_path=hooks_path)
    path = Path(raw)
    return (path if path.is_absolute() else repo / path).resolve()


def _verify_existing(git_path, target, common, branch, base, hooks_path):
    if target.is_symlink() or not target.is_dir():
        raise WorktreeError("owned worktree path exists but is not a directory: {}".format(target))
    if not os.path.lexists(target / ".git"):
        raise WorktreeError("owned worktree path exists but is not a Git worktree: {}".format(target))
    _, top = _git(git_path, target, "rev-parse", "--show-toplevel", hooks_path=hooks_path)
    if Path(top).resolve() != target.resolve():
        raise WorktreeError("existing worktree resolves to a different checkout: {}".format(target))
    if _common_dir(git_path, target, hooks_path) != common:
        raise WorktreeError("existing worktree belongs to a different Git repository")
    rc, current_branch = _git(git_path, target, "symbolic-ref", "--quiet", "--short", "HEAD",
                              allow=(0, 1), hooks_path=hooks_path)
    if rc != 0:
        raise WorktreeError("existing worktree has a detached HEAD; expected branch {}".format(branch))
    if current_branch != branch:
        raise WorktreeError("existing worktree is on unexpected branch {}".format(current_branch))
    rc, _ = _git(git_path, target, "merge-base", "--is-ancestor", base, "HEAD", allow=(0, 1), hooks_path=hooks_path)
    if rc == 1:
        raise WorktreeError("existing worktree does not descend from requested base revision")


def provision_edit_worktree(source_repo, state_dir, run_id, participant_id, base_commit, git_path,
                            revision=1):
    """Create or verify the owned participant worktree and return its execution context.

    Research and read-only tasks should not call this function. The source checkout is never
    reset, checked out, committed, merged, or pushed; Git only gains a linked worktree and a
    local branch. Existing owned worktrees are reused without moving their HEAD. A resume
    passes a revision above 1 and a checkpoint commit as ``base_commit``; it gets a distinct
    branch and worktree, so a live older worker never shares its tree.
    """
    if not isinstance(run_id, str) or not run_id or not isinstance(participant_id, str) or not participant_id:
        raise WorktreeError("run_id and participant_id must be nonempty strings")
    if not isinstance(base_commit, str) or not _REVISION.fullmatch(base_commit):
        raise WorktreeError("base_commit must be a full 40- or 64-character commit SHA")
    if not isinstance(revision, int) or isinstance(revision, bool) or revision < 1:
        raise WorktreeError("revision must be a positive integer")
    if not isinstance(source_repo, (str, os.PathLike)) or not Path(source_repo).is_absolute():
        raise WorktreeError("source_repo must be an absolute path to the canonical checkout root")
    source_input = Path(source_repo)
    try:
        source = source_input.resolve(strict=True)
    except (OSError, TypeError, ValueError) as exc:
        raise WorktreeError("source repository does not exist: {}".format(source_input)) from exc
    if not source.is_dir():
        raise WorktreeError("source_repo is not a directory")
    if not isinstance(git_path, str) or not os.path.isabs(git_path) or not os.path.isfile(git_path) or not os.access(git_path, os.X_OK):
        raise WorktreeError("git_path must be an absolute path to an executable git")

    try:
        state = Path(state_dir).expanduser().absolute().resolve()
    except (OSError, TypeError, ValueError) as exc:
        raise WorktreeError("state_dir must be a usable filesystem path") from exc
    if state == source or state.is_relative_to(source):
        raise WorktreeError("state_dir must be outside the source checkout")
    try:
        state.mkdir(parents=True, exist_ok=True, mode=0o700)
    except OSError as exc:
        raise WorktreeError("state_dir must be a usable directory: {}".format(exc)) from exc
    worktrees = state / "worktrees"
    hooks_path = state / ".team-empty-hooks"
    for path, label in ((worktrees, "worktrees state path"), (hooks_path, "hook suppression path")):
        if path.is_symlink():
            raise WorktreeError("{} must be a real directory".format(label))
        try:
            path.mkdir(mode=0o700, exist_ok=True)
        except OSError as exc:
            raise WorktreeError("{} must be a real directory: {}".format(label, exc)) from exc
        if not path.is_dir():
            raise WorktreeError("{} must be a real directory".format(label))
        try:
            os.chmod(path, 0o700)
        except OSError as exc:
            raise WorktreeError("{} must be a real directory: {}".format(label, exc)) from exc
    if any(hooks_path.iterdir()):
        raise WorktreeError("hook suppression path must be an empty directory")
    target = _owned_path(state, run_id, participant_id, revision)
    branch = _branch_name(run_id, participant_id, revision)

    _, top = _git(git_path, source, "rev-parse", "--show-toplevel", hooks_path=hooks_path)
    if Path(top).resolve() != source:
        raise WorktreeError("source_repo must name the canonical Git checkout root")
    common = _common_dir(git_path, source, hooks_path)
    _, base = _git(git_path, source, "rev-parse", "--verify", base_commit + "^{commit}", hooks_path=hooks_path)
    if not _REVISION.fullmatch(base):
        raise WorktreeError("git did not resolve base_commit to a full commit SHA")

    with _lock(state):
        if target.parent.is_symlink():
            raise WorktreeError("owned worktree parent must not be a symlink")
        target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        if not target.parent.resolve().is_relative_to(worktrees.resolve()):
            raise WorktreeError("owned worktree parent escapes configured state directory")
        # A state folder can be deleted while its worktree registration survives. Prune
        # only when this owned worktree is missing, so a healthy checkout never deregisters
        # an unrelated worktree whose volume happens to be absent.
        if os.path.lexists(target):
            _verify_existing(git_path, target, common, branch, base, hooks_path)
        else:
            _git(git_path, source, "worktree", "prune", "--expire=now", hooks_path=hooks_path)
            rc, _ = _git(git_path, source, "show-ref", "--verify", "--quiet", "refs/heads/" + branch,
                         allow=(0, 1), hooks_path=hooks_path)
            if rc == 0:
                # A failed `worktree add -b` can leave the branch ref behind. Reuse
                # it only when no worktree holds it and it still descends from the
                # requested base; otherwise the leftover needs human inspection.
                _, listing = _git(git_path, source, "worktree", "list", "--porcelain",
                                  hooks_path=hooks_path)
                if "branch refs/heads/" + branch in listing.splitlines():
                    raise WorktreeError("expected branch is already checked out elsewhere")
                ancestor, _ = _git(git_path, source, "merge-base", "--is-ancestor", base,
                                   "refs/heads/" + branch, allow=(0, 1), hooks_path=hooks_path)
                if ancestor != 0:
                    raise WorktreeError("expected branch already exists without its owned worktree")
                _git(git_path, source, "worktree", "add", "--quiet", str(target), branch,
                     hooks_path=hooks_path)
            else:
                _git(git_path, source, "worktree", "add", "--quiet", "-b", branch, str(target), base,
                     hooks_path=hooks_path)
            try:
                os.chmod(target, 0o700)
            except OSError as exc:
                raise WorktreeError("owned worktree must be a real directory: {}".format(exc)) from exc
            _verify_existing(git_path, target, common, branch, base, hooks_path)
    return {"cwd": str(target), "branch": branch, "base_revision": base}


def checkpoint_for(provenance, git_path):
    """Resolve a dispatched edit's branch tip as a resume checkpoint.

    The worktree is used when it still sits on the recorded branch. If it is gone or
    detached, the branch ref in the source repository is authoritative. The guard reads
    path names between the recorded base and the tip, so it never inspects file contents.
    """
    if not isinstance(provenance, dict):
        raise WorktreeError("dispatch provenance is required")
    source = provenance.get("source_repo")
    base = provenance.get("base_commit")
    branch = provenance.get("branch")
    worktree = provenance.get("worktree")
    if not isinstance(source, str) or not os.path.isabs(source):
        raise WorktreeError("recorded source repository is missing")
    if not isinstance(base, str) or not _REVISION.fullmatch(base):
        raise WorktreeError("recorded base commit is missing")
    if not isinstance(branch, str) or not branch:
        raise WorktreeError("recorded relay branch is missing")
    if team_git.executable(git_path) is None:
        raise WorktreeError("git_path must be an absolute path to an executable git")
    cwd, ref = Path(source), "refs/heads/" + branch
    if isinstance(worktree, str) and worktree:
        candidate = Path(worktree)
        if candidate.is_dir() and os.path.lexists(candidate / ".git"):
            rc, current = _git(git_path, candidate, "symbolic-ref", "--quiet", "--short", "HEAD",
                               allow=(0, 1))
            if rc == 0 and current == branch:
                cwd, ref = candidate, "HEAD"
    rc, tip = _git(git_path, cwd, "rev-parse", "--verify", ref + "^{commit}", allow=(0, 128))
    if rc != 0 or not _REVISION.fullmatch(tip):
        raise WorktreeError("relay branch {} is missing; the checkpoint cannot be read".format(branch))
    ancestor, _ = _git(git_path, cwd, "merge-base", "--is-ancestor", base, tip, allow=(0, 1))
    if ancestor != 0:
        raise WorktreeError("checkpoint {} does not descend from recorded base {}".format(tip, base))
    # -z: without it Git quotes unusual names, and a quoted ".env" passes the guard.
    _, listing = _git(git_path, cwd, "log", "-z", "--name-only", "--pretty=format:",
                      "{}..{}".format(base, tip))
    _, tree_diff = _git(git_path, cwd, "diff", "-z", "--name-only", base, tip)
    changed = sorted({path for path in (listing + "\0" + tree_diff).split("\0") if path})
    return {"commit": tip, "base": base, "branch": branch,
            "worktree": worktree if isinstance(worktree, str) else None,
            "changed": changed, "unsafe": [path for path in changed if _unsafe_path(path)]}
