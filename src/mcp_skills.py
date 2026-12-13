"""Modern stdio MCP and a snapshot of the bundled, text-only Relay skill."""
from __future__ import annotations

import hashlib
import re
import stat
import sys

VERSION = "2026-07-28"
PREFIX = "io.modelcontextprotocol/"
EXTENSION = PREFIX + "skills"
URI_ROOT = "skill://agent-relay/"
FILES = ("SKILL.md", "references/adapters.md", "references/api.md", "references/use-cases.md")
CACHE = {"ttlMs": 0, "cacheScope": "private"}
MAX_FILE_BYTES = 100_000


def _frontmatter(text):
    # Decode the exact two-field frontmatter shape in the bundled source, not arbitrary
    # YAML. Fail closed if it changes, rather than publishing incomplete metadata.
    match = re.match(r"\A---\nname: (agent-relay)\ndescription: >-\n((?:  [^\s].*\n)+)---\n",
                     text.replace("\r\n", "\n"))
    if not match:
        raise ValueError("unexpected bundled skill frontmatter")
    name, description = match.groups()
    return {"name": name, "description": " ".join(line[2:] for line in description.splitlines())}


def _read_file(root, relative):
    path = root
    for part in relative.split("/"):
        path = path / part
        if path.is_symlink():
            raise ValueError("bundled skill must not contain symlinks")
    if not stat.S_ISREG(path.stat().st_mode):
        raise ValueError("bundled skill must use regular files")
    # Paths are compiled allowlist entries only; nothing from a request is opened.
    with path.open("rb") as handle:
        raw = handle.read(MAX_FILE_BYTES + 1)
    if len(raw) > MAX_FILE_BYTES:
        raise ValueError("bundled skill file too large")
    return raw


class Catalog:
    def __init__(self, checkout):
        checkout = checkout.resolve()
        root = checkout / "skills" / "agent-relay"
        if root.resolve(strict=True) != root or not root.is_dir():
            raise ValueError("bundled skill directory is missing or symlinked")
        self.text = {}
        self.manifest = []
        for path in FILES:
            raw = _read_file(root, path)
            uri = URI_ROOT + path
            self.text[uri] = raw.decode("utf-8")
            self.manifest.append({"uri": uri, "digest": "sha256:" + hashlib.sha256(raw).hexdigest(),
                                  "size": len(raw)})
        self.uri = URI_ROOT + "SKILL.md"
        self.frontmatter = _frontmatter(self.text[self.uri])

    def entry(self):
        return {"uri": self.uri, "frontmatter": dict(self.frontmatter),
                "resources": [dict(resource) for resource in self.manifest]}

    def resources(self):
        return [{"uri": item["uri"], "size": item["size"], "mimeType": "text/markdown",
                 "name": (self.frontmatter["name"] if item["uri"] == self.uri
                          else item["uri"][len(URI_ROOT):]),
                 **({"description": self.frontmatter["description"]}
                    if item["uri"] == self.uri else {})}
                for item in self.manifest]


def is_modern(rpc):
    params = rpc.get("params")
    meta = params.get("_meta") if isinstance(params, dict) else None
    return rpc["method"] == "server/discover" or (
        isinstance(meta, dict) and PREFIX + "protocolVersion" in meta)


def wrap(handler, checkout, rpc_error, server_info):
    """Add modern wire shapes to the local stdio process."""
    try:
        catalog = Catalog(checkout)
    except (OSError, ValueError, RuntimeError) as exc:
        catalog = None
        print(f"Agent Relay skills catalog unavailable at {checkout / 'skills' / 'agent-relay'}: "
              f"{exc}. Restore the bundled skill files or reinstall Agent Relay.", file=sys.stderr)

    def handle(rpc):
        method = rpc["method"]
        params = rpc.get("params")
        meta = params.get("_meta") if isinstance(params, dict) else None
        if not is_modern(rpc):
            if method in ("skills/list", "skills/get", "resources/list", "resources/read",
                          "resources/templates/list"):
                raise rpc_error(-32601, "Modern discovery is required for skill resources")
            return handler(rpc)
        if not isinstance(rpc.get("id"), (str, int)) or isinstance(rpc["id"], bool):
            raise rpc_error(-32600, "Invalid request ID")
        if not isinstance(meta, dict) or not isinstance(meta.get(PREFIX + "protocolVersion"), str):
            raise rpc_error(-32602, "A protocol version is required")
        version = meta[PREFIX + "protocolVersion"]
        if version != VERSION:
            raise rpc_error(-32022, "Unsupported protocol version", {"requested": version, "supported": [VERSION]})
        if not isinstance(meta.get(PREFIX + "clientCapabilities"), dict):
            raise rpc_error(-32602, "Client capabilities must be an object")

        if method == "server/discover":
            legacy = handler({"method": "initialize"})
            capabilities = dict(legacy["capabilities"])
            if catalog is not None:
                capabilities.update(resources={}, extensions={EXTENSION: {}})
            value = {"supportedVersions": [VERSION], "capabilities": capabilities,
                     "instructions": legacy["instructions"], **CACHE}
        elif method in ("tools/list", "tools/call", "ping"):
            value = handler(rpc)
            if method == "tools/list":
                value = {**value, **CACHE}
        elif catalog is None:
            raise rpc_error(-32601, "Method not found")
        elif method in ("skills/list", "resources/list", "resources/templates/list"):
            if "cursor" in params:
                raise rpc_error(-32602, "No further page")
            if method == "skills/list":
                value = {"skills": [catalog.entry()], **CACHE}
            elif method == "resources/list":
                value = {"resources": catalog.resources(), **CACHE}
            else:
                value = {"resourceTemplates": [], **CACHE}
        elif method in ("skills/get", "resources/read"):
            uri = params.get("uri")
            if not isinstance(uri, str) or uri not in catalog.text:
                raise rpc_error(-32602, "Unknown skill resource")
            if method == "skills/get":
                if uri != catalog.uri:
                    raise rpc_error(-32602, "Unknown skill")
                value = {"skill": catalog.entry(), **CACHE}
            else:
                value = {"contents": [{"uri": uri, "mimeType": "text/markdown", "text": catalog.text[uri]}],
                         **CACHE}
        else:
            raise rpc_error(-32601, "Method not found")
        return {**value, "resultType": "complete", "_meta": {PREFIX + "serverInfo": dict(server_info)}}

    return handle
