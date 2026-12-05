#!/usr/bin/env python3
"""agent-artifacts: a local HTTP service for publishing and reading HTML artifacts.

The API origin serves the index and the JSON API. Artifact HTML is served from a
second loopback port so untrusted HTML has a different origin. State lives in
``~/.local/state/agent-relay/artifacts``.

    python3 src/artifact_server.py
"""
from __future__ import annotations

import json
import re
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import artifact_store as store

LOOPBACK = ("127.0.0.1", "localhost", "::1")
OVERLAY_SCRIPT = Path(__file__).resolve().parent / "artifacts_web" / "overlay.js"
REVIEW_TEMPLATE = Path(__file__).resolve().parent / "artifacts_web" / "view.html"


class _ResponseMixin:
    """Response helpers shared by the API and content origins."""

    def log_message(self, *args):
        pass

    def _send(self, status, body, content_type="application/json", extra=None):
        if isinstance(body, str):
            body = body.encode("utf-8")
        # Answering without consuming the request body leaves those bytes in the
        # socket, where HTTP/1.1 framing reads them as the next request line.
        if not getattr(self, "_body_consumed", True) and \
                (self.headers.get("content-length") or "0").strip() != "0":
            self.close_connection = True
        headers = dict(extra or {})
        if self.close_connection and "Connection" not in headers:
            headers["Connection"] = "close"
        self.send_response(status)
        self.send_header("content-type", content_type)
        self.send_header("content-length", str(len(body)))
        self.send_header("cache-control", "no-store")
        for key, value in headers.items():
            self.send_header(key, value)
        self.end_headers()
        # A HEAD response carries the same headers and content-length but no body.
        if not getattr(self, "_head_only", False):
            self.wfile.write(body)
        self._head_only = False

    def _json(self, status, value, extra=None):
        self._send(status, json.dumps(value), "application/json", extra)

    def _error(self, status, code, message=None, extra=None):
        payload = {"error": code}
        if message:
            payload["message"] = message
        self._json(status, payload, extra)


class Handler(_ResponseMixin, BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_HEAD(self):
        self._head_only = True
        self.do_GET()
    server_version = "agent-artifacts"

    def _body(self):
        self._body_consumed = False
        if self.headers.get("transfer-encoding"):
            self.close_connection = True
            raise ValueError("chunked bodies are not supported")
        try:
            length = int(self.headers.get("content-length") or 0)
        except ValueError:
            self.close_connection = True
            raise ValueError("invalid content-length") from None
        if length < 0:
            self.close_connection = True
            raise ValueError("invalid content-length")
        if length > store.MAX_BODY:
            self.close_connection = True
            raise ValueError("body too large")
        if not length:
            self._body_consumed = True
            return {}
        raw = self.rfile.read(length)
        self._body_consumed = True
        try:
            value = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, ValueError):
            raise ValueError("body must be JSON")
        if not isinstance(value, dict):
            raise ValueError("body must be a JSON object")
        return value

    def _redirect(self, location):
        self.send_response(302)
        self.send_header("location", location)
        self.send_header("content-length", "0")
        self.send_header("cache-control", "no-store")
        self.end_headers()

    def do_GET(self):
        self._route("GET")

    def do_POST(self):
        self._route("POST")

    def do_DELETE(self):
        self._route("DELETE")

    def _route(self, method):
        self._body_consumed = False
        try:
            if not store.allow_remote():
                host = (self.headers.get("host") or "").strip().lower()
                hostname = host.rsplit(":", 1)[0].strip("[]") if host else ""
                if hostname not in LOOPBACK:
                    # A DNS-rebinding page resolves its own name to loopback and
                    # becomes same-origin with this service; only a loopback
                    # Host header can be trusted.
                    return self._error(400, "invalid_host")
            if method in ("POST", "DELETE") and self.headers.get("x-artifacts-client") != "1":
                # A cross-origin <img>, <form> or fetch cannot set this header
                # without a preflight we never grant, so an artifact page cannot
                # drive the API from inside the review frame. DELETE is a state
                # change too, so it needs the same guard.
                return self._error(400, "missing_client_header",
                                   "state changing calls need the x-artifacts-client header")

            parsed = urlsplit(self.path)
            path = parsed.path
            query = {key: values[-1] for key, values in parse_qs(parsed.query).items()}
            if path == "/healthz":
                return self._json(200, {"ok": True, "artifacts": len(store.all_artifacts()),
                                        "dir": str(store.state_dir())})
            if path == "/":
                return self._send(200, store.index_page(store.all_artifacts()),
                                  "text/html; charset=utf-8")
            if path == "/v1/artifacts":
                if method == "GET":
                    return self._json(200, {"artifacts": [
                        store.artifact_summary(item) for item in store.all_artifacts()]})
                return self._error(405, "method_not_allowed", extra={"Allow": "GET"})
            if path == "/v1/publish":
                if method != "POST":
                    return self._error(405, "method_not_allowed", extra={"Allow": "POST"})
                payload = self._body()
                for name in ("html", "title", "slug", "note", "session", "cwd"):
                    value = payload.get(name)
                    if value is not None and not isinstance(value, str):
                        return self._error(400, "invalid_publish", f"{name} must be a string")
                try:
                    result = store.publish(
                        payload.get("html"), title=payload.get("title"),
                        slug=payload.get("slug"), note=payload.get("note"),
                        handle=payload.get("as") or payload.get("handle"),
                        session=payload.get("session"), cwd=payload.get("cwd"))
                except ValueError as exc:
                    return self._error(400, "invalid_publish", str(exc))
                return self._json(201, result)
            match = re.fullmatch(r"/v1/artifacts/([^/]+)/comments", path)
            if match:
                slug = match.group(1)
                if method == "GET":
                    return self._comments(slug, query)
                if method != "POST":
                    return self._error(405, "method_not_allowed",
                                       extra={"Allow": "GET, POST"})
                payload = self._body()
                if not isinstance(payload.get("body"), str):
                    return self._error(400, "invalid_comment", "body must be a string")
                try:
                    comment = store.add_comment(
                        slug, payload.get("body"),
                        author=payload.get("author") or "owner",
                        version=payload.get("version"), anchor=payload.get("anchor"),
                        to=payload.get("to"))
                except KeyError:
                    return self._error(404, "not_found")
                except ValueError as exc:
                    return self._error(400, "invalid_comment", str(exc))
                return self._json(201, comment)
            match = re.fullmatch(r"/v1/comments/([^/]+)/(reply|status|release)", path)
            if match:
                if method != "POST":
                    return self._error(405, "method_not_allowed", extra={"Allow": "POST"})
                comment_id, action = match.group(1), match.group(2)
                payload = self._body()
                try:
                    if action == "reply":
                        if not isinstance(payload.get("body"), str):
                            return self._error(400, "invalid_reply", "body must be a string")
                        value = store.reply(comment_id, payload.get("body"),
                                            author=payload.get("author") or "agent")
                    elif action == "release":
                        handle = payload.get("author") or payload.get("as")
                        if not handle:
                            return self._error(400, "missing_handle")
                        if not isinstance(handle, str):
                            return self._error(400, "invalid_request", "author must be a string")
                        value = store.release(comment_id, handle)
                    else:
                        value = store.set_status(comment_id, payload.get("status"),
                                                 author=payload.get("author") or "owner")
                except KeyError:
                    return self._error(404, "not_found")
                except ValueError as exc:
                    return self._error(400, "invalid_request", str(exc))
                return self._json(200, value)
            match = re.fullmatch(r"/v1/artifacts/([^/]+)/(attach|detach|heartbeat|sessions)", path)
            if match:
                slug, action = match.group(1), match.group(2)
                if action == "sessions":
                    if method != "GET":
                        return self._error(405, "method_not_allowed", extra={"Allow": "GET"})
                    return self._sessions(slug)
                if method != "POST":
                    return self._error(405, "method_not_allowed", extra={"Allow": "POST"})
                payload = self._body()
                if action == "attach":
                    return self._attach(slug, payload)
                if action == "detach":
                    return self._detach(slug, payload)
                return self._heartbeat(slug, payload)
            match = re.fullmatch(r"/v1/artifacts/([^/]+)/(inbox|wait)", path)
            if match:
                slug, action = match.group(1), match.group(2)
                if action == "inbox":
                    if method != "GET":
                        return self._error(405, "method_not_allowed", extra={"Allow": "GET"})
                    return self._inbox(slug, query)
                if method != "POST":
                    return self._error(405, "method_not_allowed", extra={"Allow": "POST"})
                return self._wait(slug, self._body(), query)
            match = re.fullmatch(r"/v1/artifacts/([^/]+)", path)
            if match:
                slug = match.group(1)
                artifact = store.load(slug)
                if artifact is None:
                    return self._error(404, "not_found")
                if method == "GET":
                    return self._json(200, store.artifact_summary(artifact))
                if method == "DELETE":
                    try:
                        store.delete_artifact(slug)
                    except KeyError:
                        return self._error(404, "not_found")
                    return self._json(200, {"deleted": slug})
                return self._error(405, "method_not_allowed", extra={"Allow": "GET, DELETE"})
            match = re.fullmatch(r"/a/([^/]+)(/raw)?", path)
            if match:
                # /a/<slug> is the review page on this origin. Its frame loads
                # the bytes from the content origin, never from here.
                slug, raw = match.group(1), bool(match.group(2))
                artifact = store.load(slug)
                if artifact is None:
                    return self._error(404, "not_found")
                if raw:
                    suffix = parsed.query and "?" + parsed.query or ""
                    return self._redirect(store.content_base() + path + suffix)
                if method != "GET":
                    return self._error(405, "method_not_allowed", extra={"Allow": "GET"})
                return self._view(artifact)
            return self._error(404, "not_found")
        except ValueError as exc:
            return self._error(400, "invalid_request", str(exc))
        except BrokenPipeError:
            pass
        except Exception as exc:  # noqa: BLE001 - never leak a stack trace
            self._error(500, "request_failed", str(exc))

    def _view(self, artifact):
        try:
            template = REVIEW_TEMPLATE.read_text(encoding="utf-8")
        except OSError:
            return self._error(500, "view_missing")
        page = store.review_page(template, artifact)
        return self._send(200, page, "text/html; charset=utf-8", {
            "content-security-policy": store.REVIEW_CSP.format(content=store.content_base()),
            "x-frame-options": "DENY",
        })

    def _sessions(self, slug):
        artifact = store.load(slug)
        if artifact is None:
            return self._error(404, "not_found")
        return self._json(200, {"slug": slug, "sessions": store.session_view(artifact),
                                "handles": store.artifact_handles(artifact),
                                "origin": artifact.get("origin"),
                                "leaseSeconds": store.LEASE_SECONDS})

    def _attach(self, slug, payload):
        body = None
        failure = None
        with store.guard():
            artifact = store.load(slug)
            if artifact is None:
                failure = (404, "not_found")
            else:
                try:
                    # Role is server-assigned: only publish() creates the origin.
                    record = store.attach(artifact, payload.get("as") or payload.get("handle"),
                                          session=payload.get("session"),
                                          cwd=payload.get("cwd"))
                except (TypeError, ValueError, AttributeError) as exc:
                    failure = (400, "invalid_attach", str(exc))
                else:
                    store.save(artifact)
                    body = {"session": record, "sessions": store.session_view(artifact),
                            "url": f"{store.public_base()}/a/{slug}"}
        if failure:
            return self._error(*failure)
        return self._json(201, body)

    def _detach(self, slug, payload):
        body = None
        failure = None
        with store.guard():
            artifact = store.load(slug)
            if artifact is None:
                failure = (404, "not_found")
            else:
                try:
                    removed = store.detach(artifact, session=payload.get("session"),
                                           handle=payload.get("as") or payload.get("handle"))
                except KeyError:
                    failure = (404, "not_found")
                except (TypeError, ValueError) as exc:
                    failure = (400, "invalid_detach", str(exc))
                else:
                    store.save(artifact)
                    body = {"detached": removed, "sessions": store.session_view(artifact)}
        if failure:
            return self._error(*failure)
        return self._json(200, body)

    def _comments(self, slug, query):
        since = query.get("since")
        try:
            since_value = int(since) if since not in (None, "") else None
        except ValueError:
            return self._error(400, "invalid_since")
        open_only = query.get("open") in ("1", "true")
        try:
            comments = store.list_comments(slug, since=since_value, open_only=open_only)
        except KeyError:
            return self._error(404, "not_found")
        return self._json(200, {"slug": slug, "comments": comments, "count": len(comments)})

    def _heartbeat(self, slug, payload):
        body = None
        failure = None
        with store.guard():
            artifact = store.load(slug)
            if artifact is None:
                failure = (404, "not_found")
            else:
                try:
                    presence = store.heartbeat(artifact, payload.get("as") or payload.get("handle"),
                                               session=payload.get("session"),
                                               lease=payload.get("lease"))
                except (TypeError, ValueError, AttributeError, OverflowError) as exc:
                    failure = (400, "invalid_heartbeat", str(exc))
                else:
                    # Presence is not a content change: keep `updated` stable.
                    store.save(artifact, touch=False)
                    body = {"presence": presence, "sessions": store.session_view(artifact)}
        if failure:
            return self._error(*failure)
        return self._json(200, body)

    def _inbox(self, slug, query):
        """Read an inbox without claiming; only POST /wait consumes comments."""
        handle = query.get("as") or query.get("handle")
        try:
            handle = store.norm_handle(handle) if handle else None
            wait = max(0, int(query.get("wait") or 0))
            since = int(query["since"]) if query.get("since") not in (None, "") else None
        except (TypeError, ValueError):
            return self._error(400, "invalid_inbox")
        if wait and self.headers.get("x-artifacts-client") != "1":
            # Without the header any artifact page could pin handler threads
            # with <img src=".../inbox?wait=600">. A plain read stays open.
            return self._error(400, "missing_client_header",
                               "waiting inbox reads need the x-artifacts-client header")
        include_all = str(query.get("all", "")).lower() in ("1", "true")
        deadline = time.time() + min(wait, store.MAX_WAIT)
        while True:
            artifact = store.load(slug)
            if artifact is None:
                return self._error(404, "not_found")
            comments = artifact["comments"]
            if isinstance(since, int):
                comments = [item for item in comments if item.get("seq", 0) > since]
            if not include_all:
                comments = [item for item in comments if item.get("status") != "resolved"]
                if handle:
                    comments = [item for item in comments
                                if handle in (item.get("to") or [])]
            comments = [store.with_delivery(artifact, item) for item in comments]
            if comments or time.time() >= deadline:
                return self._json(200, {"slug": slug, "handle": handle,
                                        "comments": comments, "count": len(comments)})
            time.sleep(0.25)

    def _wait(self, slug, payload, query):
        def pick(name):
            value = payload.get(name)
            return query.get(name) if value is None else value

        handle = pick("as") or pick("handle")
        if not handle:
            return self._error(400, "missing_handle")
        try:
            wait = max(0, int(pick("wait") or 0))
            lease = int(pick("lease")) if pick("lease") is not None else None
            since = int(pick("since")) if pick("since") not in (None, "") else None
        except (TypeError, ValueError):
            return self._error(400, "invalid_wait")
        include_all = str(pick("all") or "").lower() in ("1", "true")
        try:
            result = store.inbox(slug, handle, session=pick("session"), wait=wait,
                                 lease=lease, include_all=include_all, since=since)
        except KeyError:
            return self._error(404, "not_found")
        except (TypeError, ValueError) as exc:
            return self._error(400, "invalid_inbox", str(exc))
        return self._json(200, result)


class ContentHandler(_ResponseMixin, BaseHTTPRequestHandler):

    def do_HEAD(self):
        self._head_only = True
        self.do_GET()
    """Serves artifact HTML and the overlay from the content origin.

    Reads only: the artifact page never writes state from this origin. The
    overlay posts messages to the review page, which performs the API call.
    """

    protocol_version = "HTTP/1.1"
    server_version = "agent-artifacts-content"

    def do_GET(self):
        try:
            self._get()
        except BrokenPipeError:
            pass
        except Exception as exc:  # noqa: BLE001 - answer instead of dropping the socket
            self._error(500, "request_failed", str(exc))

    def do_POST(self):
        self.close_connection = True
        self._error(405, "method_not_allowed", extra={"Allow": "GET"})

    def do_PUT(self):
        self.close_connection = True
        self._error(405, "method_not_allowed", extra={"Allow": "GET"})

    def do_DELETE(self):
        self.close_connection = True
        self._error(405, "method_not_allowed", extra={"Allow": "GET"})

    def _get(self):
        parsed = urlsplit(self.path)
        path = parsed.path
        query = {key: values[-1] for key, values in parse_qs(parsed.query).items()}
        if path == "/healthz":
            return self._send(200, "ok", "text/plain; charset=utf-8")
        if path == "/_artifacts/overlay.js":
            try:
                script = OVERLAY_SCRIPT.read_bytes()
            except OSError:
                return self._error(404, "not_found")
            return self._send(200, script, "application/javascript; charset=utf-8",
                              {"x-content-type-options": "nosniff"})
        match = re.fullmatch(r"/a/([^/]+)(/raw)?", path)
        if not match:
            return self._error(404, "not_found")
        slug = match.group(1)
        try:
            html, number = store.served_version(slug, query.get("v"))
        except ValueError:
            return self._error(400, "invalid_version")
        if html is None:
            return self._error(404, "not_found")
        # The bare page is the stored bytes; review=1 is the review view.
        if not match.group(2) and query.get("review") == "1":
            html = store.inject_overlay(html, slug, number)
        return self._send(200, html, "text/html; charset=utf-8",
                          {"content-security-policy": store.ARTIFACT_CSP.format(
                              origin=store.public_base())})


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv and argv[0] in ("-h", "--help"):
        print(__doc__.strip())
        return 0
    if store.HOST not in LOOPBACK and not store.allow_remote():
        sys.exit(
            f"agent-artifacts refuses to bind {store.HOST}: it is a local-only service with no\n"
            "authentication. Set AGENT_ARTIFACTS_ALLOW_REMOTE=1 only if you have put an\n"
            "authenticated proxy in front of it.")
    store.state_dir().mkdir(parents=True, exist_ok=True)
    server = ThreadingHTTPServer((store.HOST, store.PORT), Handler)
    server.daemon_threads = True
    content = ThreadingHTTPServer((store.HOST, store.CONTENT_PORT), ContentHandler)
    content.daemon_threads = True
    threading.Thread(target=content.serve_forever, daemon=True).start()
    print(f"agent-artifacts listening on http://{store.HOST}:{store.PORT} "
          f"(artifacts on http://{store.HOST}:{store.CONTENT_PORT}, "
          f"state {store.state_dir()})", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        content.shutdown()
        content.server_close()
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
