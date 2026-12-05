"""Prepare a bounded, local agent-relay issue draft for human review."""
import re
import unicodedata
from urllib.parse import urlencode

REPOSITORY = "https://github.com/Ami-Khokhar/agent-relay/issues/new"
# This repository's prefilled issues/new page stopped answering 200 at a measured total URL
# length between 6828 and 6900 characters, depending on the content (2026-12-05; wider
# front-end limits of 8192 do not protect this route). The field caps below are derived from a
# fixed 6500 ceiling: the worst accepted draft encodes to 6427 characters, so the link always
# opens and no draft is refused as too long.
MAX_FORM_URL = 6500
LIMIT = 250
VERSION_LIMIT = 80
_CATEGORIES = {"crash", "incorrect_behavior", "unavailable", "other"}
_OPERATIONS = {"start", "delegate", "wait", "cancel", "workflow", "mcp", "other"}
_SYSTEMS = {"Linux", "macOS", "Windows", "Other"}
_VERSION = re.compile(r"(?:unknown|[0-9a-fA-F]{7,40}|v?(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?)\Z")
_SECRET = re.compile(r"(?i)(?:\b(?:AKIA|ASIA)[A-Z0-9]{16}\b|"
                     r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----|"
                     r"\b[a-z][a-z0-9+.-]*://[^/@\s]+@|"
                     r"\b[A-Z0-9_-]*(?:SECRET|TOKEN|PASSWORD|PASSWD|CREDENTIAL|"
                     r"API[_-]?KEY|ACCESS[_-]?KEY|PRIVATE[_-]?KEY|AUTH[_-]?KEY)"
                     r"[A-Z0-9_-]*\b\s*[:=]\s*[^,;\s]+|"
                     r"gh[pousr]_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{20,}|"
                     r"sk-[A-Za-z0-9_-]{20,}|"
                     # A Bearer value is refused when it is at least 16 characters, or when the
                     # run after the scheme holds a digit or symbol. A short value of letters
                     # only ("Bearer auth" in prose) is indistinguishable from the sentence, so
                     # it is not caught; see the feedback section of DESIGN.md.
                     r"Bearer\s+(?:[A-Za-z0-9._~+/=-]{16,}|"
                     r"[A-Za-z0-9._~+/=-]*[0-9._~+/=-][A-Za-z0-9._~+/=-]*)|"
                     r"xox[baprs]-[A-Za-z0-9-]{10,})")


def _field(value, name, choices=None, required=True, limit=LIMIT):
    if not isinstance(value, str) or len(value) > limit or (required and not value.strip()):
        raise ValueError("invalid " + name + ": provide text up to " + str(limit) + " characters")
    value = value.strip()
    if choices is not None and value not in choices:
        raise ValueError("invalid " + name + ": choose a supported value")
    return value


def _free_text(value, name, limit=LIMIT):
    value = _field(value, name, limit=limit)
    if any(unicodedata.category(char) in ("Cc", "Cf", "Cs") for char in value):
        raise ValueError("unsupported control or bidirectional character in " + name)
    if _SECRET.search(value):
        raise ValueError("draft contains a credential-like value; remove it before preparing a report")
    return value


def prepare_feedback(category, operation, system, version, blocked_action="", workaround=""):
    """Return a draft and canonical issue-form link; performs no I/O."""
    if (not isinstance(blocked_action, str) or not blocked_action.strip() or
            not isinstance(workaround, str) or not workaround.strip()):
        raise ValueError("a concrete blocked action and workaround actually used are required")
    category = _field(category, "category", _CATEGORIES)
    operation = _field(operation, "operation", _OPERATIONS)
    system = _field(system, "system", _SYSTEMS)
    version = _free_text(version, "version", limit=VERSION_LIMIT)
    if not version.isascii() or not _VERSION.fullmatch(version):
        raise ValueError("version must be SemVer, a 7-40 character hex revision, or unknown")
    blocked_action = _free_text(blocked_action, "blocked action")
    workaround = _free_text(workaround, "workaround")
    title = "[Relay problem] " + category.replace("_", " ")
    body = ("## Error category\n" + category + "\n\n## Operation\n" + operation +
            "\n\n## Agent-relay version\n" + version + "\n\n## OS family\n" + system +
            "\n\n## Blocked action\n" + blocked_action +
            "\n\n## Workaround used\n" + workaround +
            "\n\nReview all public contents in GitHub before clicking Submit.\n")
    # There is no second length bound: the per-field limits above already cap this draft, and
    # urlencode writes each UTF-8 byte as "%XX", so one code point costs at most 12 URL
    # characters. With LIMIT 250 and VERSION_LIMIT 80 the largest accepted draft (both
    # narrative fields and the version at their limits, every code point astral) encodes to
    # 6427 characters, under MAX_FORM_URL and well under the ~6828 measured failing length.
    # A second bound is what made #123's two bounds contradict each other.
    form_url = REPOSITORY + "?" + urlencode({"title": title, "body": body})
    return {"title": title, "body": body, "formUrl": form_url}
