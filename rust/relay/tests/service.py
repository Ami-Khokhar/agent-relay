#!/usr/bin/env python3
"""Integration tests for the native relay service (build agent-relay first)."""
from abort import Abort
from recover import Recover
from update_state import UpdateState
from revision_build import RevisionBuild
from native_update import NativeUpdate, NativeUpdateRegressions
from artifact_update import ArtifactUpdate
from release_rehearsal import ReleaseRehearsal
from release_updates import ReleaseUpdates
from signed_publish import SignedPublish
from update_flow import UpdateFlow
from events import EventServiceTest
from peers import DeviceTrustTest
from delivery_peers import DurableDeliveryTest
from remote_tasks import RemoteTaskTest
from workspace import WorkspaceTest
import base64
import json
import sqlite3
import hashlib
from unittest.mock import patch
import http.client
import http.server
import threading
import os
from pathlib import Path
import socket
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'src'))
sys.path.insert(0, str(ROOT / 'test'))
from relay_helpers import Relay, PYTHON
from failed_claim_cases import FailedClaimCases
import artifact_store
from execution_history import ExecutionHistory
import delivery
import team_history
from teams import TeamStore
from mcp_skills import PREFIX, VERSION, EXTENSION, URI_ROOT, FILES

def _native_binary():
    override = os.environ.get('AGENT_RELAY_NATIVE_BIN')
    if override:
        return Path(override)
    target = Path(os.environ.get('CARGO_TARGET_DIR', Path(__file__).resolve().parents[1] / 'target'))
    return target / 'debug/agent-relay'


BIN = _native_binary()
TOKEN = 'integration-test-token'


def outcome_cursor_payload(cursor):
    # Cursor format (journal.rs encode_cursor): base64url(JSON).hex_hmac.
    # The exp is regenerated on every encode, so exact string equality
    # across calls is time-dependent; compare the payload semantics instead.
    encoded = cursor.split('.')[0]
    padded = encoded + '=' * (-len(encoded) % 4)
    return json.loads(base64.urlsafe_b64decode(padded))


class ServiceTest(FailedClaimCases, unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        agents = Path(self.tmp.name) / 'agents.json'
        source_repo = Path(self.tmp.name) / 'source-repo'
        self.source_repo = source_repo
        self.source_commit = None
        worker = Path(self.tmp.name) / 'worker.py'
        team_worker = Path(self.tmp.name) / 'team-worker.py'
        team_worker.write_text('''import json, os, sys, urllib.request, urllib.error
request = json.load(sys.stdin)
token = os.environ["AGENT_RELAY_TEAM_TOKEN"]
assert not any(os.environ.get(name) for name in ("AGENT_RELAY_TOKEN", "A2A_RELAY_TOKEN", "AGENT_RELAY_WORKER_TOKEN"))
url = os.environ["AGENT_RELAY_URL"]
team = os.environ["AGENT_RELAY_TEAM_ID"]
participant = os.environ["AGENT_RELAY_TEAM_PARTICIPANT_ID"]
headers = {"Authorization": "Bearer " + token}
with urllib.request.urlopen(urllib.request.Request(url + "/v1/teams/" + team, headers=headers)) as response:
    own_team_status = response.status
    own_team = json.load(response)
denied_req = urllib.request.Request(url + "/v1/tasks", data=json.dumps({"agentId":"echo","input":"forbidden"}).encode(), headers={**headers, "Content-Type":"application/json"})
try:
    urllib.request.urlopen(denied_req).close()
    task_submit_status = 200
except urllib.error.HTTPError as exc:
    task_submit_status = exc.code
print(json.dumps({"protocolVersion":"relay.adapter/v1", "status":"completed", "output":json.dumps({"ownTeamStatus":own_team_status,"participantMatches":any(p["id"] == participant for p in own_team["team"]["participants"]),"taskSubmitStatus":task_submit_status,"cwd":os.getcwd()})}))
''')
        worker.write_text('''import json, os, sys, time, urllib.request, urllib.error
request = json.load(sys.stdin)
token = os.environ["AGENT_RELAY_WORKER_TOKEN"]
parent = os.environ["AGENT_RELAY_PARENT_TASK_ID"]
body = json.dumps({"agentId": "echo", "input": "child"}).encode()
req = urllib.request.Request(os.environ["RELAY_URL"] + "/v1/tasks", data=body, headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"})
try:
    with urllib.request.urlopen(req) as response:
        child = json.load(response)
except urllib.error.HTTPError as exc:
    if request["task"]["input"] != "expect-depth-rejection":
        raise
    child = {"status": exc.code, "body": json.load(exc)}
    checks = {}
    for method, path, data in [("GET", "/v1/delegation/history", None),
                               ("POST", "/v1/delegation/proposals", b'{}')]:
        restricted = urllib.request.Request(os.environ["RELAY_URL"] + path, data=data,
                    headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"}, method=method)
        try:
            urllib.request.urlopen(restricted).close()
            checks[path] = 200
        except urllib.error.HTTPError as denied:
            checks[path] = denied.code
    for suffix in ["?taskId=" + parent, "?taskId=wrong", "?sessionId=other"]:
        query = urllib.request.Request(os.environ["RELAY_URL"] + "/v1/delegation/policy" + suffix,
                    headers={"Authorization": "Bearer " + token})
        try:
            with urllib.request.urlopen(query) as response:
                checks[suffix] = response.status
        except urllib.error.HTTPError as denied:
            checks[suffix] = denied.code
    child["restricted"] = checks
with open(os.environ["RESULT_FILE"], "w") as f:
    json.dump({"token": token, "parent": parent, "child": child}, f)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": request["task"]["input"]}))
''')
        self.team_token_file = Path(self.tmp.name) / 'team-token'
        slow_team_worker = Path(self.tmp.name) / 'slow-team-worker.py'
        slow_team_worker.write_text('''import json, os, sys, time
json.load(sys.stdin)
with open(os.environ['TEAM_TOKEN_FILE'], 'w') as f:
    f.write(os.environ['AGENT_RELAY_TEAM_TOKEN'])
time.sleep(30)
print(json.dumps({"protocolVersion":"relay.adapter/v1","status":"completed","output":"late"}))
''')
        readonly_worker = Path(self.tmp.name) / 'readonly-worker.py'
        readonly_worker.write_text('''import json, sys
json.load(sys.stdin)
print(json.dumps({"protocolVersion":"relay.adapter/v1","status":"completed","output":json.dumps(sys.argv[1:])}))
''')
        probe_worker = Path(self.tmp.name) / 'probe-worker.py'
        probe_worker.write_text('''import json, os, sys, time
req = json.load(sys.stdin)
_oplog = os.environ.get("ADAPTER_LOG_FILE", "")
if _oplog:
    _entry = {k: req.get(k) for k in ("operation", "triggerId", "eventId", "taskId", "harnessRef", "sessionId", "agentId", "urgency")}
    with open(_oplog, "a") as f:
        f.write(json.dumps(_entry) + "\\n")
def _launch_gate(ref):
    _gdir = os.environ.get("PROBE_GATE_DIR", "")
    if not _gdir:
        return
    os.makedirs(_gdir, exist_ok=True)
    with open(os.path.join(_gdir, ref + ".launch-started"), "w") as f:
        f.write("go")
    _end = time.time() + 8
    while time.time() < _end and not os.path.exists(os.path.join(_gdir, ref + ".launch-release")):
        time.sleep(0.02)
if req.get("operation") == "steerSession":
    entry = {k: req.get(k) for k in ("operation", "eventId", "harnessRef", "sessionId", "agentId", "urgency")}
    with open(os.environ["STEER_LOG_FILE"], "a") as f:
        f.write(json.dumps(entry) + "\\n")
    if req["harnessRef"].startswith("steer-gated-"):
        _launch_gate(req["harnessRef"])
    if req["harnessRef"].startswith("steer-bad"):
        print("garbage"); sys.exit()
    status = "refused" if req["harnessRef"].startswith("steer-refuse") else "accepted"
    print(json.dumps({"protocolVersion": "relay.adapter/v1", "operation": "steerSession", "status": status, "harnessRef": req["harnessRef"], "workspace": req["workspace"], "eventId": req["eventId"]}))
    sys.exit()
if req.get("operation") == "resumeSession":
    entry = {k: req.get(k) for k in ("operation", "triggerId", "taskId", "harnessRef", "sessionId", "agentId")}
    with open(os.environ["RESUME_LOG_FILE"], "a") as f:
        f.write(json.dumps(entry) + "\\n")
    if req["harnessRef"].startswith("gatedresume-"):
        _launch_gate(req["harnessRef"])
    if req["harnessRef"].startswith("slowresume-"):
        time.sleep(10)
    if req["harnessRef"].startswith("badresume-"):
        print("garbage"); sys.exit()
    print(json.dumps({"protocolVersion": "relay.adapter/v1", "operation": "resumeSession", "status": "accepted", "harnessRef": req["harnessRef"], "workspace": req["workspace"]}))
    sys.exit()
if req.get("operation") != "probeSession":
    print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": req["task"]["input"]}))
    sys.exit()
ref = req["harnessRef"]
ctl = {}
cpath = os.environ.get("PROBE_CONTROL_FILE", "")
if os.path.exists(cpath):
    ctl = json.load(open(cpath))
behavior = ctl.get(ref) or ("busy" if ref.startswith("busy-") else "garbage" if ref.startswith("garbage-") else "slow" if ref.startswith("slow-") else "expired" if ref.startswith("expired-") else "mismatch" if ref.startswith("mismatch-") else "ws-mismatch" if ref.startswith("ws-") else "idle")
if behavior == "slow":
    time.sleep(3)
if behavior.startswith("gate-"):
    _gdir = os.environ.get("PROBE_GATE_DIR", "")
    if _gdir:
        os.makedirs(_gdir, exist_ok=True)
        with open(os.path.join(_gdir, ref + ".started"), "w") as f:
            f.write("go")
        _end = time.time() + 1.6
        while time.time() < _end and not os.path.exists(os.path.join(_gdir, ref + ".release")):
            time.sleep(0.02)
    behavior = "busy" if behavior == "gate-busy" else "idle"
if behavior == "garbage":
    print("not json")
    sys.exit()
print(json.dumps({"protocolVersion": "relay.adapter/v1", "operation": "probeSession", "status": "idle" if behavior in ("mismatch", "ws-mismatch") else behavior if behavior in ("idle", "busy", "expired") else "unknown", "harnessRef": "different-ref" if behavior == "mismatch" else ref, "workspace": "/different-workspace" if behavior == "ws-mismatch" else req["workspace"], "canSteer": ref.startswith("steer-")}))
''')
        self.probe_control = Path(self.tmp.name) / 'probe-control.json'
        self.probe_control.write_text('{}')
        self.resume_log = Path(self.tmp.name) / 'resume-log.jsonl'
        self.steer_log = Path(self.tmp.name) / 'steer-log.jsonl'
        self.adapter_log = Path(self.tmp.name) / 'adapter-log.jsonl'
        self.probe_gate_dir = Path(self.tmp.name) / 'probe-gate'
        self.probe_gate_dir.mkdir(exist_ok=True)
        self.worker_result = Path(self.tmp.name) / 'worker-result.json'
        cancel_branch = Path(self.tmp.name) / 'cancel-branch.py'
        cancel_branch.write_text('''import json, os, sys, time, urllib.request
json.load(sys.stdin)
url = os.environ["AGENT_RELAY_URL"]
token = os.environ["AGENT_RELAY_WORKER_TOKEN"]
def submit(agent, text):
    req = urllib.request.Request(url + "/v1/tasks", data=json.dumps({"agentId": agent, "input": text}).encode(), headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"})
    with urllib.request.urlopen(req) as response:
        return json.load(response)
quick = submit("echo", "quick child")
child = submit("cancel-child", "child work")
remote = submit("cancel-remote", "remote-slow")
with open(os.environ["BRANCH_FILE"], "w") as f:
    json.dump({"token": token, "parent": os.environ["AGENT_RELAY_PARENT_TASK_ID"], "quick": quick["id"], "child": child["id"], "remote": remote["id"]}, f)
time.sleep(30)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": "branch late"}))
''')
        cancel_child = Path(self.tmp.name) / 'cancel-child.py'
        cancel_child.write_text('''import json, os, sys, time, urllib.request
json.load(sys.stdin)
with open(os.environ["CHILD_TOKEN_FILE"], "w") as f:
    f.write(os.environ["AGENT_RELAY_WORKER_TOKEN"])
req = urllib.request.Request(os.environ["AGENT_RELAY_URL"] + "/v1/tasks", data=json.dumps({"agentId": "cancel-grandchild", "input": "grandchild work"}).encode(), headers={"Authorization": "Bearer " + os.environ["AGENT_RELAY_WORKER_TOKEN"], "Content-Type": "application/json"})
with urllib.request.urlopen(req) as response:
    json.load(response)
time.sleep(30)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": "child late"}))
''')
        cancel_grandchild = Path(self.tmp.name) / 'cancel-grandchild.py'
        cancel_grandchild.write_text('''import json, os, sys, time
json.load(sys.stdin)
with open(os.environ["GRANDCHILD_TOKEN_FILE"], "w") as f:
    f.write(os.environ["AGENT_RELAY_WORKER_TOKEN"])
time.sleep(30)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": "grandchild late"}))
''')
        self.branch_file = Path(self.tmp.name) / 'cancel-branch.json'
        self.child_token_file = Path(self.tmp.name) / 'cancel-child-token'
        self.grandchild_token_file = Path(self.tmp.name) / 'cancel-grandchild-token'
        self.received = []
        self.remote_finished = []
        received = self.received
        remote_finished = self.remote_finished
        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                parsed = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                if parsed.get('operation') == 'probeSession':
                    ref = parsed.get('harnessRef', '')
                    if ref.startswith('garbage-'):
                        body, ctype = b'not json', 'text/plain'
                    else:
                        status = 'busy' if ref.startswith('busy-') else 'expired' if ref.startswith('expired-') else 'unknown' if ref.startswith('unknown-') else 'idle'
                        body = json.dumps({'protocolVersion': 'relay.adapter/v1', 'operation': 'probeSession', 'status': status, 'harnessRef': 'different-ref' if ref.startswith('mismatch-') else ref, 'workspace': parsed.get('workspace', ''), 'canSteer': ref.startswith('steer-')}).encode()
                        ctype = 'application/json'
                    self.send_response(200); self.send_header('Content-Type', ctype); self.send_header('Content-Length', str(len(body)))
                    self.end_headers(); self.wfile.write(body); return
                received.append((parsed, dict(self.headers)))
                if parsed.get('task', {}).get('input') == 'remote-slow':
                    time.sleep(2)
                    remote_finished.append(parsed['task']['id'])
                body = json.dumps({'protocolVersion': 'relay.adapter/v1', 'status': 'completed', 'output': 'remote late' if parsed.get('task', {}).get('input') == 'remote-slow' else 'http success'}).encode()
                self.send_response(200)
                self.send_header('Content-Type', 'application/json')
                self.send_header('Content-Length', str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            def log_message(self, *args):
                pass
        server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        # This fixture starts once per test, so keep server.shutdown polling short.
        thread = threading.Thread(
            target=lambda: server.serve_forever(poll_interval=0.02), daemon=True)
        thread.start()

        def stop_server():
            server.shutdown()
            thread.join()
            server.server_close()
        self.addCleanup(stop_server)
        # Reserve the daemon port only after the adapter server has bound,
        # and hold the reservation until just before the daemon binds it.
        # Picking and freeing a port first let the adapter take the same
        # ephemeral port on Linux. The daemon then could not bind, and
        # /v1/status hit the adapter, whose 501 HTML reply is not JSON.
        daemon_port_sock = socket.socket()
        daemon_port_sock.bind(('127.0.0.1', 0))
        self.port = daemon_port_sock.getsockname()[1]
        self.addCleanup(daemon_port_sock.close)
        agents.write_text(json.dumps({'agents': [
            {'id': 'lead', 'type': 'stdio', 'command': sys.executable,
             'args': [str(worker)], 'delegateTo': ['echo'],
             'env': {'RELAY_URL': 'http://127.0.0.1:%d' % self.port,
                     'RESULT_FILE': str(self.worker_result)}},
            {'id': 'http', 'type': 'http', 'url': 'http://127.0.0.1:%d/' % server.server_port},
            {'id': 'readonly-command', 'type': 'command', 'command': '/bin/echo',
             'readOnly': {'args': ['--read-only'], 'inputSeparator': '--'}},
            {'id': 'readonly', 'type': 'stdio', 'command': sys.executable,
             'args': [str(readonly_worker)], 'readOnly': {'args': ['--read-only']}},
            {'id': 'sandboxed', 'type': 'stdio', 'command': sys.executable,
             'args': [str(readonly_worker)], 'readOnly': {'args': ['--read-only'], 'sandbox': True},
             'cwd': str(source_repo)},
            {'id': 'rootless', 'type': 'stdio', 'command': sys.executable,
             'args': [str(readonly_worker)], 'readOnly': {'sandbox': True}},
            {'id': 'echo', 'type': 'command', 'command': '/bin/echo'},
            {'id': 'fail', 'type': 'command', 'command': '/bin/false'},
            {'id': 'slow', 'type': 'command', 'command': '/bin/sh',
             'args': ['-c', 'sleep 2; echo "$0"']},
            {'id': 'team-worker', 'type': 'stdio', 'command': sys.executable,
             'args': [str(team_worker)], 'allowedRoots': [str(source_repo)]},
            {'id': 'slow-team-worker', 'type': 'stdio', 'command': sys.executable,
             'args': [str(slow_team_worker)], 'allowedRoots': [str(source_repo)],
             'env': {'TEAM_TOKEN_FILE': str(self.team_token_file)}},
            {'id': 'probe-stdio', 'type': 'stdio', 'command': sys.executable, 'args': [str(probe_worker)], 'sessionResume': {'enabled': True}, 'env': {'PROBE_CONTROL_FILE': str(self.probe_control), 'RESUME_LOG_FILE': str(self.resume_log), 'STEER_LOG_FILE': str(self.steer_log), 'ADAPTER_LOG_FILE': str(self.adapter_log), 'PROBE_GATE_DIR': str(self.probe_gate_dir)}},
            {'id': 'probe-steer', 'type': 'stdio', 'command': sys.executable, 'args': [str(probe_worker)], 'sessionResume': {'enabled': True, 'canSteer': True}, 'env': {'PROBE_CONTROL_FILE': str(self.probe_control), 'RESUME_LOG_FILE': str(self.resume_log), 'STEER_LOG_FILE': str(self.steer_log), 'ADAPTER_LOG_FILE': str(self.adapter_log), 'PROBE_GATE_DIR': str(self.probe_gate_dir)}},
            {'id': 'probe-noopt', 'type': 'stdio', 'command': sys.executable, 'args': [str(probe_worker)], 'env': {'PROBE_CONTROL_FILE': str(self.probe_control)}},
            {'id': 'probe-http', 'type': 'http', 'url': 'http://127.0.0.1:%d/' % server.server_port, 'sessionResume': {'enabled': True}},
            {'id': 'probe-http-steer', 'type': 'http', 'url': 'http://127.0.0.1:%d/' % server.server_port, 'sessionResume': {'enabled': True, 'canSteer': True}},
            {'id': 'cancel-branch', 'type': 'stdio', 'command': sys.executable,
             'args': [str(cancel_branch)], 'delegateTo': ['echo', 'cancel-child', 'cancel-remote'],
             'env': {'BRANCH_FILE': str(self.branch_file)}},
            {'id': 'cancel-child', 'type': 'stdio', 'command': sys.executable,
             'args': [str(cancel_child)], 'delegateTo': ['cancel-grandchild'],
             'env': {'CHILD_TOKEN_FILE': str(self.child_token_file)}},
            {'id': 'cancel-grandchild', 'type': 'stdio', 'command': sys.executable,
             'args': [str(cancel_grandchild)],
             'env': {'GRANDCHILD_TOKEN_FILE': str(self.grandchild_token_file)}},
            {'id': 'cancel-remote', 'type': 'http', 'url': 'http://127.0.0.1:%d/' % server.server_port},
        ]}))
        self.env = dict(os.environ, XDG_STATE_HOME=self.tmp.name, AGENT_RELAY_STATE_DIR=self.tmp.name,
                        AGENT_RELAY_TOKEN=TOKEN, AGENT_RELAY_PORT=str(self.port),
                        AGENT_ARTIFACTS_DIR=str(Path(self.tmp.name) / 'artifacts'),
                        AGENT_RELAY_AGENTS_FILE=str(agents), A2A_AGENTS_FILE=str(agents),
                        AGENT_RELAY_MAX_ACTIVE='1',
                        # An empty path turns a probe off: a busy machine would refuse every workflow.
                        AGENT_RELAY_SYSCTL='', AGENT_RELAY_PMSET='',
                        AGENT_RELAY_PREFERENCES_FILE=str(Path(self.tmp.name) / 'preferences.json'))
        # The daemon must start as owner; a caller shell's worker tokens and relay URL are not the test's.
        for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID', 'AGENT_RELAY_URL'):
            self.env.pop(key, None)
        self.proc = None
        # Cleanups run last first: stop the daemon, then wait out its probe adapters, then
        # remove the folder they write into.
        self.addCleanup(self._wait_for_probe_workers)
        self.addCleanup(self.stop)
        daemon_port_sock.close()
        self.start()

    def start(self):
        self.proc = subprocess.Popen([str(BIN), 'serve'], env=self.env,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                self.fail('daemon exited: ' + self.proc.stderr.read().decode())
            try:
                self.request('GET', '/v1/status')
                return
            except (OSError, urllib.error.URLError, json.JSONDecodeError):
                time.sleep(.05)
        self.fail('daemon did not start')

    def _wait_for_probe_workers(self):
        # Adapters run in process groups of their own, so they outlive the daemon: an automatic
        # resume can still be writing its logs and gate files after the test's last assertion.
        worker = str(Path(self.tmp.name) / 'probe-worker.py')
        deadline = time.monotonic() + 15
        while subprocess.run(['pgrep', '-f', worker], stdout=subprocess.DEVNULL).returncode == 0:
            self.assertLess(time.monotonic(), deadline, 'a probe adapter outlived the daemon')
            time.sleep(.05)

    def stop(self):
        if self.proc:
            if self.proc.poll() is None:
                self.proc.terminate()
                try:
                    self.proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    self.proc.kill()
                    self.proc.wait()
            self.proc.stderr.close()
            self.proc = None

    def kill_relay(self):
        self.proc.kill()
        self.proc.wait()
        self.stop()

    def claim_host(self):
        return 'http://127.0.0.1:%d' % self.port, TOKEN, Path(self.tmp.name)

    def request(self, method, path, body=None, token=TOKEN, timeout=5):
        headers = {'Content-Type': 'application/json'}
        if token is not None:
            headers['Authorization'] = 'Bearer ' + token
        req = urllib.request.Request('http://127.0.0.1:%d%s' % (self.port, path),
                                     data=None if body is None else json.dumps(body).encode(),
                                     headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as response:
                return response.status, json.load(response)
        except urllib.error.HTTPError as e:
            return e.code, json.loads(e.read())

    def submit(self, agent='echo', text='hello', **extra):
        status, task = self.request('POST', '/v1/tasks', dict(agentId=agent, input=text, **extra))
        self.assertIn(status, (200, 202))
        return task

    def wait(self, task, statuses=('completed', 'failed', 'cancelled', 'timed_out')):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            _, value = self.request('GET', '/v1/tasks/' + task['id'])
            if value['status'] in statuses:
                return value
            time.sleep(.05)
        self.fail('task did not reach %s: %s' % (statuses, value))

    def open_stream(self, token=TOKEN, last_event_id=None,
                    path='/v1/outcomes/stream', method='GET'):
        conn = http.client.HTTPConnection('127.0.0.1', self.port, timeout=5)
        headers = {}
        if token is not None:
            headers['Authorization'] = 'Bearer ' + token
        if last_event_id is not None:
            headers['Last-Event-ID'] = last_event_id
        conn.request(method, path, headers=headers)
        return conn, conn.getresponse()

    def stream_error(self, **kwargs):
        conn, response = self.open_stream(**kwargs)
        try:
            return response.status, json.loads(response.read())
        finally:
            response.close()
            conn.close()

    def read_sse_frame(self, response):
        frame = {'id': None, 'event': None, 'data': None, 'comment': None}
        while True:
            line = response.readline()
            if not line:
                return None
            text = line.decode().strip()
            if not text:
                return frame
            if text.startswith(':'):
                frame['comment'] = text[1:].strip()
            elif text.startswith('id:'):
                frame['id'] = text[3:].strip()
            elif text.startswith('data:'):
                frame['data'] = json.loads(text[5:].strip())
            elif text.startswith('event:'):
                frame['event'] = text[6:].strip()

    def read_sse_event(self, response):
        while True:
            frame = self.read_sse_frame(response)
            if frame is None or frame['data'] is not None:
                return frame

    @staticmethod
    def close_stream(conn, response):
        try:
            response.close()
        finally:
            conn.close()

    # Helpers for the #655 regression tests below.
    def _named_session(self, name):
        status, session = self.request('POST', '/v1/sessions', {'name': name})
        self.assertEqual(status, 201, session)
        return session['sessionId']

    def _bind_session(self, sid, ref, agent='probe-stdio'):
        status, body = self.request('POST', '/v1/sessions/%s/harness-bindings' % sid,
                                    {'agentId': agent, 'harnessRef': ref,
                                     'workspace': str(Path(self.tmp.name).resolve())})
        self.assertIn(status, (200, 201), body)
        return body

    def _capability(self, sid, agent='probe-stdio'):
        status, body = self.request('GET', '/v1/sessions/%s/capability?agentId=%s' % (sid, agent))
        self.assertEqual(status, 200, body)
        return body

    def _set_probe(self, ref, behavior):
        ctl = json.loads(self.probe_control.read_text())
        ctl[ref] = behavior
        self.probe_control.write_text(json.dumps(ctl))

    @staticmethod
    def _entries(path, **match):
        if not path.exists():
            return []
        rows = []
        for line in path.read_text().splitlines():
            if not line.strip():
                continue
            try:
                row = json.loads(line)
            except ValueError:
                continue
            if all(row.get(k) == v for k, v in match.items()):
                rows.append(row)
        return rows

    def _wait_for(self, predicate, what, timeout=8):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate():
                return
            time.sleep(.02)
        self.fail('timed out waiting for ' + what)

    def _outcome_row(self, task_id):
        with sqlite3.connect(Path(self.tmp.name) / 'executions.sqlite3') as db:
            return db.execute('SELECT status, stale, acknowledgedAt, delegator FROM task_outcomes WHERE taskId=?',
                              (task_id,)).fetchone()

    def set_python_policy(self, changes):
        script = "import delegation_preferences as p; p.set_policy(" + repr(changes) + ")"
        env = dict(self.env, PYTHONPATH=str(Path(__file__).resolve().parents[3] / 'src'))
        subprocess.run([sys.executable, '-c', script], env=env, check=True)

    def init_dispatch_repo(self):
        self.source_repo.mkdir(exist_ok=True)
        subprocess.run(['git', 'init', '-q', str(self.source_repo)], check=True)
        subprocess.run(['git', '-C', str(self.source_repo), 'config', 'user.email', 'test@example.invalid'], check=True)
        subprocess.run(['git', '-C', str(self.source_repo), 'config', 'user.name', 'Integration Test'], check=True)
        (self.source_repo / 'README').write_text('dispatch fixture\n')
        subprocess.run(['git', '-C', str(self.source_repo), 'add', 'README'], check=True)
        subprocess.run(['git', '-C', str(self.source_repo), 'commit', '-qm', 'initial'], check=True)
        self.source_commit = subprocess.check_output(['git', '-C', str(self.source_repo), 'rev-parse', 'HEAD'], text=True).strip()

    def wait_workflow(self, workflow_id):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            status, value = self.request('GET', '/v1/workflows/' + workflow_id)
            self.assertEqual(status, 200)
            if value['status'] in ('completed', 'failed', 'cancelled'):
                return value
            time.sleep(.05)
        self.fail('workflow did not finish: %s' % value)

    def test_imports_python_workflow_history_without_replaying(self):
        self.stop()
        python = Relay({'id': 'echo', 'command': PYTHON, 'args': ['-c', 'import sys; print(sys.argv[1])']},
                       env={'AGENT_RELAY_STATE_DIR': self.tmp.name})
        self.addCleanup(python.close)
        status, submitted = python.request('POST', '/v1/workflows', {'name': 'legacy', 'steps': [
            {'id': 'first', 'agentId': 'echo', 'input': 'original'},
            {'id': 'second', 'agentId': 'echo', 'needs': ['first'], 'input': '{{first.output}}'},
        ]})
        self.assertEqual(status, 202)
        deadline = time.time() + 15
        while time.time() < deadline:
            _, original = python.request('GET', '/v1/workflows/' + submitted['id'])
            if original['status'] == 'completed':
                break
            time.sleep(.02)
        self.assertEqual(original['status'], 'completed')
        python.close()
        self.start()
        path = Path(self.tmp.name) / 'workflows' / (submitted['id'] + '.jsonl')
        journal = path.read_bytes()
        before = self.request('GET', '/v1/history/tasks?workflowId=' + submitted['id'])[1]['tasks']
        status, imported = self.request('GET', '/v1/workflows/' + submitted['id'])
        self.assertEqual(status, 200, imported)
        self.assertEqual(imported['status'], 'completed')
        self.assertEqual([s['output'] for s in imported['steps']], [s['output'] for s in original['steps']])
        self.assertEqual(self.request('GET', '/v1/workflows/' + submitted['id'])[1], imported)
        self.assertIn(submitted['id'], [v['id'] for v in self.request('GET', '/v1/workflows')[1]['workflows']])
        self.assertEqual(self.request('POST', '/v1/workflows/' + submitted['id'] + '/resume')[0], 409)
        self.assertEqual(self.request('DELETE', '/v1/workflows/' + submitted['id'])[0], 409)
        self.assertEqual(path.read_bytes(), journal)
        self.assertFalse((Path(self.tmp.name) / 'workflows-native' / (submitted['id'] + '.json')).exists())
        self.assertEqual(self.request('GET', '/v1/history/tasks?workflowId=' + submitted['id'])[1]['tasks'], before)

        bad_id = 'wf-' + 'f' * 32
        bad = path.parent / (bad_id + '.jsonl')
        bad.write_bytes(journal + b'{broken')
        status, result = self.request('GET', '/v1/workflows/' + bad_id)
        self.assertEqual((status, result['error']), (500, 'python_workflow_import_error'))
        self.assertEqual(self.request('GET', '/v1/workflows')[0], 500)
        self.assertEqual(bad.read_bytes(), journal + b'{broken')
        bad.unlink()
        for kind in ('symlink', 'fifo', 'oversized'):
            if kind == 'symlink':
                bad.symlink_to(path)
            elif kind == 'fifo':
                os.mkfifo(bad)
            else:
                with bad.open('wb') as handle:
                    handle.truncate(16 * 1024 * 1024 + 1)
            with self.subTest(kind=kind):
                status, result = self.request('GET', '/v1/workflows/' + bad_id)
                self.assertEqual((status, result['error']), (500, 'python_workflow_import_error'))
            bad.unlink()

    def test_workflow_interpolation_replay_and_cycle(self):
        spec = {'requestId': 'workflow-replay', 'steps': [
            {'id': 'first', 'agentId': 'echo', 'input': 'hello'},
            {'id': 'second', 'agentId': 'echo', 'needs': ['first'],
             'input': 'result: {{first.output}}'}]}
        self.assertEqual(self.request('POST', '/v1/workflows', spec, token=None)[0], 401)
        status, run = self.request('POST', '/v1/workflows', spec)
        self.assertIn(status, (200, 202))
        status, replay = self.request('POST', '/v1/workflows', spec)
        self.assertIn(status, (200, 202))
        self.assertEqual(replay['id'], run['id'])
        conflict = dict(spec, name='different')
        self.assertEqual(self.request('POST', '/v1/workflows', conflict)[0], 409)
        result = self.wait_workflow(run['id'])
        self.assertEqual(result['status'], 'completed')
        self.assertIn('hello', result['steps'][1]['output'])
        self.assertIn('result:', result['steps'][1]['output'])
        _, before = self.request('GET', '/v1/tasks')
        cycle = {'steps': [{'id': 'self', 'agentId': 'echo', 'input': 'x', 'needs': ['self']}]}
        self.assertEqual(self.request('POST', '/v1/workflows', cycle)[0], 400)
        _, after = self.request('GET', '/v1/tasks')
        self.assertEqual(before, after)

    def test_workflow_cancel_child(self):
        status, run = self.request('POST', '/v1/workflows', {'steps': [
            {'id': 'slow', 'agentId': 'slow', 'input': 'wait'}]})
        self.assertIn(status, (200, 202))
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            _, current = self.request('GET', '/v1/workflows/' + run['id'])
            if current['steps'][0]['taskIds']:
                break
            time.sleep(.05)
        task_id = current['steps'][0]['taskIds'][0]
        status, cancelled = self.request('DELETE', '/v1/workflows/' + run['id'])
        self.assertEqual(status, 200)
        self.assertEqual(cancelled['status'], 'cancelled')
        self.assertEqual(self.wait({'id': task_id})['status'], 'cancelled')

    def test_workflow_usage_and_spoof_rejection(self):
        for field in ('workflowId', 'stepId'):
            status, _ = self.request('POST', '/v1/tasks',
                                     {'agentId': 'echo', 'input': 'x', field: 'spoof'})
            self.assertEqual(status, 400)
        status, run = self.request('POST', '/v1/workflows', {'steps': [
            {'id': 'work', 'agentId': 'echo', 'input': 'hello'}]})
        self.assertIn(status, (200, 202))
        result = self.wait_workflow(run['id'])
        self.assertEqual(result['status'], 'completed')
        status, usage = self.request('GET', '/v1/history/usage?workflowId=' + run['id'])
        self.assertEqual(status, 200)
        self.assertEqual(usage['totals']['taskCount'], 1)
        self.assertEqual(usage['byWorkflow'][0]['workflowId'], run['id'])

    def test_workflow_resume_completed_after_restart(self):
        status, run = self.request('POST', '/v1/workflows', {'steps': [
            {'id': 'work', 'agentId': 'echo', 'input': 'persisted'}]})
        self.assertIn(status, (200, 202))
        completed = self.wait_workflow(run['id'])
        self.assertEqual(completed['status'], 'completed')
        self.stop()
        self.start()
        status, _ = self.request('POST', '/v1/workflows/' + run['id'] + '/resume')
        self.assertIn(status, (200, 202))
        restored = self.wait_workflow(run['id'])
        self.assertEqual(restored['status'], 'completed')
        self.assertEqual(restored['steps'][0]['output'], completed['steps'][0]['output'])
        self.assertEqual(restored['steps'][0]['taskIds'], completed['steps'][0]['taskIds'])

    def test_workflow_foreach_retry_and_failed_predecessor(self):
        spec = {'steps': [
            {'id': 'fan', 'agentId': 'echo', 'input': '{{index}}:{{item}}',
             'foreach': ['alpha', 'beta']},
            {'id': 'failure', 'agentId': 'fail', 'input': 'fail', 'retries': 1},
            {'id': 'dependent', 'agentId': 'echo', 'input': 'never', 'needs': ['failure']}]}
        status, run = self.request('POST', '/v1/workflows', spec)
        self.assertIn(status, (200, 202))
        result = self.wait_workflow(run['id'])
        self.assertEqual(result['status'], 'failed')
        steps = {step['id']: step for step in result['steps']}
        self.assertEqual(steps['fan']['status'], 'completed')
        outputs = json.loads(steps['fan']['output'])
        self.assertIn('0:alpha', outputs[0])
        self.assertIn('1:beta', outputs[1])
        self.assertEqual(steps['failure']['status'], 'failed')
        self.assertEqual(steps['failure']['attempts'], 2)
        self.assertEqual(steps['dependent']['status'], 'skipped')
        self.assertEqual(steps['dependent']['taskIds'], [])

    def test_python_preferences_enforce_timeout_and_concurrency(self):
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '2'
        self.stop()
        self.start()
        self.set_python_policy({'concurrency': 1, 'timeoutMs': 500})
        self.assertEqual(self.request('POST', '/v1/tasks',
                                     {'agentId': 'slow', 'input': 'x', 'timeoutMs': 501})[0], 400)
        first = self.submit('slow')
        self.wait(first, ('running',))
        second = self.submit('slow')
        self.assertEqual(self.request('GET', '/v1/tasks/' + second['id'])[1]['status'], 'queued')
        self.assertEqual(self.wait(first)['status'], 'timed_out')
        self.assertEqual(self.wait(second)['status'], 'timed_out')

    def test_python_depth_policy_and_worker_owner_restrictions(self):
        self.set_python_policy({'maxDepth': 0})
        root = self.submit('lead', 'expect-depth-rejection')
        self.assertEqual(self.wait(root)['status'], 'completed')
        info = json.loads(self.worker_result.read_text())
        child = info['child']
        self.assertEqual(child['status'], 409)
        self.assertEqual(child['body']['error'], 'delegation_depth_exceeded')
        self.assertEqual(child['restricted'], {'/v1/delegation/history': 403,
                                               '/v1/delegation/proposals': 403,
                                               '?taskId=' + info['parent']: 200,
                                               '?taskId=wrong': 403, '?sessionId=other': 403})

    def test_proposal_round_trip_with_python(self):
        self.set_python_policy({'concurrency': 1})
        status, proposal = self.request('POST', '/v1/delegation/proposals',
                                        {'changes': {'timeoutMs': 250}, 'reason': 'test'})
        self.assertEqual(status, 201)
        status, history = self.request('GET', '/v1/delegation/history')
        self.assertEqual(status, 200)
        self.assertIn(proposal['id'], json.dumps(history))
        self.assertIn(self.request('POST', '/v1/delegation/approve',
                                   {'proposalId': proposal['id']})[0], (404, 405))
        env = dict(self.env, PYTHONPATH=str(Path(__file__).resolve().parents[3] / 'src'))
        script = ("import delegation_preferences as p; "
                  "assert p.proposals()[-1]['id'] == " + repr(proposal['id']) + "; "
                  "p.approve(" + repr(proposal['id']) + ")")
        subprocess.run([sys.executable, '-c', script], env=env, check=True)
        self.assertEqual(self.wait(self.submit('slow'))['status'], 'timed_out')

    def test_replay_after_timeout_cap_tightens(self):
        self.set_python_policy({'timeoutMs': 2000})
        original = self.submit('slow', requestId='policy-replay', timeoutMs=1500)
        self.set_python_policy({'timeoutMs': 100})
        replay = self.submit('slow', requestId='policy-replay', timeoutMs=1500)
        self.assertEqual(replay['id'], original['id'])

    def test_workspace_and_session_policy_overrides(self):
        env = dict(self.env, PYTHONPATH=str(Path(__file__).resolve().parents[3] / 'src'))
        script = ("import delegation_preferences as p; "
                  "p.set_policy({'timeoutMs': 900}); "
                  "p.set_policy({'timeoutMs': 600}, workspace=" + repr(self.tmp.name) + "); "
                  "p.set_policy({'timeoutMs': 300}, session_id='scope-test')")
        subprocess.run([sys.executable, '-c', script], env=env, check=True)
        from urllib.parse import urlencode
        path = '/v1/delegation/policy?'
        status, value = self.request('GET', path + urlencode({'workspace': self.tmp.name}))
        self.assertEqual(status, 200)
        self.assertEqual(value['policy']['timeoutMs'], 600)
        status, value = self.request('GET', path + urlencode({'workspace': self.tmp.name, 'sessionId': 'scope-test'}))
        self.assertEqual(status, 200)
        self.assertEqual(value['policy']['timeoutMs'], 300)
        self.assertEqual(self.request('POST', '/v1/tasks', {'agentId': 'slow', 'input': 'x',
                         'sessionId': 'scope-test', 'timeoutMs': 301})[0], 400)

    def test_named_sessions(self):
        status, session = self.request('POST', '/v1/sessions', {'name': ' First '})
        self.assertEqual(status, 201)
        session_id = session['sessionId']
        self.assertEqual(session['name'], 'First')
        task = self.submit('slow', sessionId=session_id)
        _, listing = self.request('GET', '/v1/sessions')
        self.assertEqual(listing['sessions'][0]['activeTasks'], 1)
        status, renamed = self.request('POST', '/v1/sessions/' + session_id + '/rename', {'name': 'Second'})
        self.assertEqual(status, 200)
        self.assertEqual(renamed['name'], 'Second')
        self.wait(task)
        _, listing = self.request('GET', '/v1/sessions')
        self.assertEqual(listing['sessions'][0]['activeTasks'], 0)
        self.stop()
        self.start()
        _, listing = self.request('GET', '/v1/sessions')
        self.assertEqual(listing['sessions'][0]['sessionId'], session_id)
        self.assertEqual(listing['sessions'][0]['name'], 'Second')

    def test_session_capability_identifies_only_idle_bound_sessions(self):
        workspace = str(Path(self.tmp.name).resolve())
        def named(name):
            status, session = self.request('POST', '/v1/sessions', {'name': name})
            self.assertEqual(status, 201, session)
            return session['sessionId']
        def bind(sid, agent='probe-stdio', ref='ref', ws=None, token=TOKEN):
            return self.request('POST', '/v1/sessions/%s/harness-bindings' % sid, {'agentId': agent, 'harnessRef': ref, 'workspace': ws or workspace}, token=token)
        def cap(sid, agent='probe-stdio', token=TOKEN):
            return self.request('GET', '/v1/sessions/%s/capability?agentId=%s' % (sid, agent), token=token)

        idle_sid = named('cap idle')
        self.assertEqual((cap(idle_sid)[1]['state'], cap(idle_sid)[1]['canResume']), ('unbound', False))
        self.assertFalse(cap(idle_sid, 'probe-noopt')[1]['supported'])
        self.assertEqual(bind(idle_sid, 'probe-noopt', 'idle-ref')[0], 409)
        self.assertEqual(bind(idle_sid, 'echo', 'idle-ref')[1]['error'], 'unsupported_agent')
        self.assertEqual(bind('missing-session', 'probe-stdio', 'idle-ref')[1]['error'], 'unknown_session')
        self.assertEqual(bind(idle_sid, 'missing-agent', 'idle-ref')[0], 404)
        for bad_ws in ('relative', '/definitely/missing'):
            self.assertEqual(bind(idle_sid, 'probe-stdio', 'idle-ref', ws=bad_ws)[0], 400, bad_ws)
        status, bound = bind(idle_sid, 'probe-stdio', 'idle-ref')
        self.assertEqual((status, bound['owner'], bound['revision'], bound['revoked']), (201, 'owner', 1, False))
        self.assertEqual(bind(idle_sid, 'probe-stdio', 'idle-ref')[0], 200)
        self.assertEqual(bind(idle_sid, 'probe-stdio', 'other-ref')[0], 409)
        Path(self.tmp.name, 'other-ws').mkdir()
        self.assertEqual(bind(idle_sid, 'probe-stdio', 'idle-ref', ws=str(Path(self.tmp.name, 'other-ws').resolve()))[0], 409)
        self.assertEqual(bind(named('cap other'), 'probe-stdio', 'idle-ref')[0], 409)
        status, view = cap(idle_sid)
        self.assertEqual((status, view['state'], view['reason'], view['canResume'], view['canSteer'], view['harnessRef'], view['workspace'], view['relayActiveTasks'], view['checkedAt'] is not None), (200, 'idle', 'ok', True, False, 'idle-ref', workspace, 0, True))
        for agent, ref, expected in (('probe-steer', 'steer-ref', False), ('probe-stdio', 'steer-plain-ref', False)):
            sid = named('cap ' + ref)
            self.assertEqual(bind(sid, agent, ref)[0], 201)
            self.assertEqual(cap(sid, agent)[1]['canSteer'], expected)
        for ref, agent, state, reason in (
                ('busy-ref', 'probe-stdio', 'busy', 'probe_busy'), ('http-idle-ref', 'probe-http', 'idle', 'ok'),
                ('garbage-http-ref', 'probe-http', 'unknown', 'probe_unknown'), ('mismatch-ref', 'probe-stdio', 'unknown', 'probe_mismatch'),
                ('ws-ref', 'probe-stdio', 'unknown', 'probe_mismatch'), ('expired-ref', 'probe-stdio', 'unknown', 'probe_unknown'),
                ('garbage-ref', 'probe-stdio', 'unknown', 'probe_unknown'), ('slow-ref', 'probe-stdio', 'unknown', 'probe_unknown')):
            sid = named('cap ' + ref)
            self.assertEqual(bind(sid, agent, ref)[0], 201, ref)
            view = cap(sid, agent)[1]
            self.assertEqual((view['state'], view['reason'], view['canResume']), (state, reason, state == 'idle'), ref)
        task = self.submit('slow', 'hold idle session', sessionId=idle_sid)
        self.wait(task, ('running',))
        view = cap(idle_sid)[1]
        self.assertEqual((view['state'], view['reason'], view['relayActiveTasks']), ('busy', 'relay_busy', 1))
        self.assertEqual(self.request('DELETE', '/v1/tasks/' + task['id'])[1]['status'], 'cancelled')
        self.assertEqual(self.wait(task)['status'], 'cancelled')
        self.assertEqual(cap(idle_sid)[1]['state'], 'idle')
        hist_sid = named('cap history')
        self.assertEqual(self.wait(self.submit('echo', 'done', sessionId=hist_sid))['status'], 'completed')
        self.assertEqual(cap(hist_sid)[1]['state'], 'unbound')
        self.assertEqual(cap(idle_sid, token=None)[0], 401)
        status, denied = cap(idle_sid, token='wrong')
        self.assertEqual((status, 'idle-ref' in json.dumps(denied)), (403, False))
        self.assertEqual(bind(named('cap fresh'), 'probe-stdio', 'sneaky-ref', token='wrong')[0], 403)
        self.assertEqual(self.wait(self.submit('lead', 'stdio input'))['status'], 'completed')
        status, denied = cap(idle_sid, token=json.loads(self.worker_result.read_text())['token'])
        self.assertEqual((status, 'idle-ref' in json.dumps(denied)), (403, False))
        self.assertEqual(self.request('GET', '/v1/sessions/%s/capability' % idle_sid)[0], 400)
        self.assertEqual(self.request('POST', '/v1/sessions/%s/capability?agentId=probe-stdio' % idle_sid, {})[0], 405)
        revoke_path = '/v1/sessions/%s/harness-bindings/probe-stdio/revoke' % idle_sid
        status, revoked = self.request('POST', revoke_path, {})
        self.assertEqual((status, revoked['revoked'], revoked['revision']), (200, True, 2))
        view = cap(idle_sid)[1]
        self.assertEqual((view['state'], view['harnessRef'], view['canResume']), ('revoked', None, False))
        self.assertEqual(self.request('POST', revoke_path, {})[1]['revision'], 2)
        self.assertEqual(self.request('POST', '/v1/sessions/%s/harness-bindings/probe-http/revoke' % idle_sid, {})[0], 404)
        self.assertEqual(bind(idle_sid, 'probe-stdio', 'idle-ref')[0], 201)
        self.assertEqual(cap(idle_sid)[1]['state'], 'idle')
        restart_sid = named('cap restart')
        self.assertEqual(bind(restart_sid, 'probe-stdio', 'restart-ref')[0], 201)
        self.assertEqual(cap(restart_sid)[1]['state'], 'idle')
        self.probe_control.write_text(json.dumps({'restart-ref': 'mismatch'}))
        self.stop(); self.start()
        view = cap(restart_sid)[1]
        self.assertEqual((view['state'], view['reason']), ('unknown', 'probe_mismatch'))
        self.probe_control.write_text('{}')
        self.assertEqual(cap(restart_sid)[1]['state'], 'idle')

    def test_resume_once_happy_race_and_fallbacks(self):
        from concurrent.futures import ThreadPoolExecutor
        workspace = str(Path(self.tmp.name).resolve())
        def named(name):
            status, session = self.request('POST', '/v1/sessions', {'name': name})
            self.assertEqual(status, 201, session)
            return session['sessionId']
        def bind(sid, ref, agent='probe-stdio'):
            status, body = self.request('POST', '/v1/sessions/%s/harness-bindings' % sid, {'agentId': agent, 'harnessRef': ref, 'workspace': workspace})
            self.assertEqual(status, 201, body)
            return body
        def consent(sid, enabled=True, agent='probe-stdio', token=TOKEN):
            return self.request('POST', '/v1/sessions/%s/resume-consent' % sid, {'agentId': agent, 'enabled': enabled}, token=token)
        def grant(sid):
            status, body = consent(sid)
            self.assertEqual((status, body['enabled']), (200, True))
        def resume(sid, task_id, agent='probe-stdio'):
            return self.request('POST', '/v1/sessions/%s/resume-once' % sid, {'agentId': agent, 'taskId': task_id})
        def pending_ids():
            status, body = self.request('GET', '/v1/outcomes/pending?limit=100')
            self.assertEqual(status, 200, body)
            return {row['taskId'] for row in body['outcomes']}
        def logged(task_id):
            if not self.resume_log.exists():
                return []
            return [e for e in (json.loads(line) for line in self.resume_log.read_text().splitlines()) if e.get('taskId') == task_id]
        def wait_logged(task_id):
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline:
                if logged(task_id):
                    return
                time.sleep(.05)
            self.fail('resume for %s never logged' % task_id)
        def done(sid, **kw):
            task = self.submit('probe-stdio', 'work', sessionId=sid, **kw)
            self.assertEqual(self.wait(task)['status'], 'completed')
            return task
        def consented(name, ref, before=True, **kw):
            sid = named(name)
            if before:
                bind(sid, ref); grant(sid)
            task = done(sid, **kw)
            if not before:
                bind(sid, ref); grant(sid)
            return sid, task
        sid, task = consented('resume happy', 'happy-ref')
        self.assertEqual(consent(sid, token='wrong')[0], 403)
        wait_logged(task['id'])
        self.assertEqual(logged(task['id'])[0]['triggerId'], 'task-outcome:' + task['id'])
        deadline = time.monotonic() + 8
        while resume(sid, task['id'])[1].get('state') != 'accepted' and time.monotonic() < deadline:
            time.sleep(.05)
        self.assertEqual(resume(sid, task['id'])[1]['state'], 'accepted')
        self.assertNotIn(task['id'], pending_ids())
        self.assertEqual(len(logged(task['id'])), 1)
        sid_nc = named('resume no consent')
        task_nc = done(sid_nc)
        bind(sid_nc, 'noconsent-ref')
        status, denied = resume(sid_nc, task_nc['id'])
        self.assertEqual((status, denied['error']), (409, 'resume_not_consented'))
        self.assertIn(task_nc['id'], pending_ids())
        self.assertEqual((logged(task_nc['id']), resume(sid_nc, 'missing-task')[0]), ([], 404))
        sid_b, task_b = consented('resume relay busy', 'busyrelay-ref', before=False)
        running = self.submit('slow', 'hold', sessionId=sid_b)
        self.wait(running, ('running',))
        status, view = resume(sid_b, task_b['id'])
        self.assertEqual((status, view['state'], view['reason']), (200, 'pending', 'relay_busy'))
        self.assertIn(task_b['id'], pending_ids())
        self.assertEqual(logged(task_b['id']), [])
        self.assertEqual(self.request('DELETE', '/v1/tasks/' + running['id'])[1]['status'], 'cancelled')
        self.wait(running)
        self.assertEqual(resume(sid_b, task_b['id'])[1]['state'], 'accepted')
        wait_logged(task_b['id'])
        sid_r, task_r = consented('resume race', 'race-ref', before=False)
        with ThreadPoolExecutor(2) as pool:
            results = list(pool.map(lambda _: resume(sid_r, task_r['id']), range(2)))
        self.assertTrue(all(r[0] == 200 for r in results), results)
        wait_logged(task_r['id'])
        self.assertEqual(len(logged(task_r['id'])), 1)
        self.assertEqual(resume(sid_r, task_r['id'])[1]['state'], 'accepted')
        self.assertEqual(len(logged(task_r['id'])), 1)
        sid_v, task_v = consented('resume revoked', 'revoke-ref', before=False)
        self.assertEqual(self.request('POST', '/v1/sessions/%s/harness-bindings/probe-stdio/revoke' % sid_v, {})[0], 200)
        status, view = resume(sid_v, task_v['id'])
        self.assertEqual((view['state'], view['reason']), ('pending', 'revoked'))
        self.assertIn(task_v['id'], pending_ids())
        self.assertEqual(logged(task_v['id']), [])
        bind(sid_v, 'revoke-ref'); grant(sid_v)
        self.assertEqual(resume(sid_v, task_v['id'])[1]['state'], 'accepted')
        wait_logged(task_v['id'])
        sid_u = named('resume unsupported')
        task_u = done(sid_u)
        self.assertEqual(consent(sid_u, agent='probe-http')[1]['error'], 'unsupported_agent')
        status, view = resume(sid_u, task_u['id'], agent='probe-http')
        self.assertEqual((view['state'], view['reason']), ('pending', 'unsupported'))
        self.assertIn(task_u['id'], pending_ids())
        self.assertEqual(logged(task_u['id']), [])
        sid_s, task_s = consented('resume silent', 'silent-ref', notify='silent')
        status, view = resume(sid_s, task_s['id'])
        self.assertEqual((view['state'], view['reason']), ('suppressed', 'notify_filtered'))
        self.assertEqual(logged(task_s['id']), [])
        sid_c = named('resume cancelled')
        task_c = self.submit('slow', 'cancel me', sessionId=sid_c)
        self.wait(task_c, ('running',))
        self.assertEqual(self.request('DELETE', '/v1/tasks/' + task_c['id'])[1]['status'], 'cancelled')
        self.wait(task_c)
        bind(sid_c, 'cancel-ref'); grant(sid_c)
        status, view = resume(sid_c, task_c['id'])
        self.assertEqual((view['state'], view['reason']), ('suppressed', 'cancelled'))
        self.assertEqual(logged(task_c['id']), [])
        self.assertIn(task_c['id'], pending_ids())
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '3'
        self.stop(); self.start()
        sid_st = named('resume stale')
        root = self.submit('cancel-branch', 'branch', sessionId=sid_st)
        deadline = time.monotonic() + 8
        while not self.branch_file.exists() and time.monotonic() < deadline:
            time.sleep(.05)
        self.assertTrue(self.branch_file.exists(), 'branch fixture never started')
        branch = json.loads(self.branch_file.read_text())
        self.assertEqual(self.wait({'id': branch['quick']})['status'], 'completed')
        self.request('DELETE', '/v1/tasks/' + root['id'])
        self.wait(root)
        bind(sid_st, 'stale-ref'); grant(sid_st)
        status, view = resume(sid_st, branch['quick'])
        self.assertEqual((view['state'], view['reason']), ('suppressed', 'stale'))
        self.assertEqual(logged(branch['quick']), [])
        sid_w = named('resume restart')
        bind(sid_w, 'slowresume-ref'); grant(sid_w)
        task_w = done(sid_w)
        wait_logged(task_w['id'])
        self.stop(); self.start()
        status, view = resume(sid_w, task_w['id'])
        self.assertEqual((status, view['state'], view['reason']), (200, 'unknown', 'restart_unknown'))
        self.assertIn(task_w['id'], pending_ids())
        time.sleep(.3)
        self.assertEqual(len(logged(task_w['id'])), 1)

    def test_steering_opt_in_happy_and_fallbacks(self):
        workspace = str(Path(self.tmp.name).resolve())
        def named(name):
            status, session = self.request('POST', '/v1/sessions', {'name': name})
            self.assertEqual(status, 201, session)
            return session['sessionId']
        def bind(sid, ref, agent='probe-steer'):
            status, body = self.request('POST', '/v1/sessions/%s/harness-bindings' % sid, {'agentId': agent, 'harnessRef': ref, 'workspace': workspace})
            self.assertEqual(status, 201, body)
            return body
        def optin(sid, enabled=True, agent='probe-steer', token=TOKEN):
            return self.request('POST', '/v1/sessions/%s/steering-opt-in' % sid, {'agentId': agent, 'enabled': enabled}, token=token)
        def grant(sid, agent='probe-steer'):
            status, body = optin(sid, agent=agent)
            self.assertEqual((status, body.get('enabled')), (200, True), body)
        def steer(sid, event, agent='probe-steer', token=TOKEN, **kw):
            body = {'agentId': agent, 'eventId': event, 'message': kw.pop('message', 'urgent question?')}
            body.update(kw)
            return self.request('POST', '/v1/sessions/%s/steer' % sid, body, token=token)
        def logged(event):
            if not self.steer_log.exists():
                return []
            return [e for e in (json.loads(line) for line in self.steer_log.read_text().splitlines()) if e.get('eventId') == event]
        def busy(ref):
            ctl = json.loads(self.probe_control.read_text())
            ctl[ref] = 'busy'
            self.probe_control.write_text(json.dumps(ctl))
        def ready(name, ref, agent='probe-steer'):
            sid = named(name)
            bind(sid, ref, agent)
            grant(sid, agent)
            busy(ref)
            return sid
        sid0 = ready('steer auth', 'steer-auth-ref')
        self.assertEqual(steer(sid0, 'steer-auth-1', token='wrong')[0], 403)
        self.assertEqual(steer(sid0, 'steer-auth-1', token=None)[0], 401)
        self.assertEqual(optin(sid0, token='wrong')[0], 403)
        self.assertEqual(steer(sid0, 'steer-auth-1', message='')[0], 400)
        self.assertEqual(steer(sid0, 'bad event!')[0], 400)
        self.assertEqual(steer(sid0, 'steer-auth-1', extra=1)[0], 400)
        self.assertEqual(logged('steer-auth-1'), [])
        sid_off = named('steer policy off')
        bind(sid_off, 'steer-policyoff-ref', 'probe-stdio'); busy('steer-policyoff-ref')
        self.assertEqual(optin(sid_off, agent='probe-stdio')[1]['error'], 'policy_disabled')
        status, view = steer(sid_off, 'steer-off-1', agent='probe-stdio', urgency='urgent')
        self.assertEqual((status, view['state'], view['reason'], view['fallback']), (200, 'pending', 'policy_disabled', 'inbox'))
        self.assertEqual(logged('steer-off-1'), [])
        sid_only = named('steer policy only')
        bind(sid_only, 'steer-policyonly-ref'); busy('steer-policyonly-ref')
        status, view = steer(sid_only, 'steer-only-1')
        self.assertEqual((view['state'], view['reason']), ('pending', 'no_consent'))
        self.assertEqual(logged('steer-only-1'), [])
        sid_happy = named('steer happy')
        bind(sid_happy, 'steer-happy-ref'); grant(sid_happy)
        status, view = steer(sid_happy, 'steer-happy-1')
        self.assertEqual((view['state'], view['reason']), ('pending', 'probe_idle'))
        self.assertEqual(logged('steer-happy-1'), [])
        busy('steer-happy-ref')
        status, view = steer(sid_happy, 'steer-happy-1')
        self.assertEqual((status, view['state'], view['duplicate'], view['fallback']), (200, 'accepted', False, None), view)
        self.assertEqual(len(logged('steer-happy-1')), 1)
        self.assertEqual(logged('steer-happy-1')[0]['urgency'], 'routine')
        status, view = steer(sid_happy, 'steer-happy-1')
        self.assertEqual((view['state'], view['duplicate']), ('accepted', True))
        self.assertEqual(len(logged('steer-happy-1')), 1)
        sid_r = ready('steer revoked', 'steer-revoked-ref')
        self.assertEqual(self.request('POST', '/v1/sessions/%s/harness-bindings/probe-steer/revoke' % sid_r, {})[0], 200)
        status, view = steer(sid_r, 'steer-revoked-1')
        self.assertEqual((view['state'], view['reason']), ('pending', 'revoked'))
        bind(sid_r, 'steer-revoked-ref')
        status, view = steer(sid_r, 'steer-revoked-1')
        self.assertEqual((view['state'], view['reason']), ('pending', 'consent_stale'))
        self.assertEqual(logged('steer-revoked-1'), [])
        grant(sid_r)
        self.assertEqual(steer(sid_r, 'steer-revoked-1')[1]['state'], 'accepted')
        self.assertEqual(len(logged('steer-revoked-1')), 1)
        sid_c = ready('steer cancelled', 'steer-cancelled-ref')
        task_c = self.submit('slow', 'cancel me', sessionId=sid_c)
        self.wait(task_c, ('running',))
        self.assertEqual(self.request('DELETE', '/v1/tasks/' + task_c['id'])[1]['status'], 'cancelled')
        self.wait(task_c)
        event_c = 'task-outcome:' + task_c['id']
        status, view = steer(sid_c, event_c)
        self.assertEqual((view['state'], view['reason'], view['fallback']), ('suppressed', 'cancelled', 'inbox'))
        self.assertEqual(logged(event_c), [])
        self.assertEqual(steer(sid_c, event_c)[1]['duplicate'], True)
        _, pending = self.request('GET', '/v1/outcomes/pending?limit=100')
        self.assertIn(event_c, [row['eventId'] for row in pending['outcomes']])
        sid_st = ready('steer stale', 'steer-stale-ref')
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '3'
        self.stop(); self.start()
        root = self.submit('cancel-branch', 'branch', sessionId=sid_st)
        deadline = time.monotonic() + 8
        while not self.branch_file.exists() and time.monotonic() < deadline:
            time.sleep(.05)
        self.assertTrue(self.branch_file.exists(), 'branch fixture never started')
        branch = json.loads(self.branch_file.read_text())
        self.assertEqual(self.wait({'id': branch['quick']})['status'], 'completed')
        self.request('DELETE', '/v1/tasks/' + root['id'])
        self.wait(root)
        event_st = 'task-outcome:' + branch['quick']
        status, view = steer(sid_st, event_st)
        self.assertEqual((view['state'], view['reason']), ('suppressed', 'stale'))
        self.assertEqual(logged(event_st), [])
        sid_f = ready('steer refused', 'steer-refuse-ref')
        status, view = steer(sid_f, 'steer-refused-1')
        self.assertEqual((view['state'], view['reason'], view['fallback']), ('refused', 'adapter_refused', 'inbox'))
        self.assertEqual(steer(sid_f, 'steer-refused-1')[1]['duplicate'], True)
        self.assertEqual(len(logged('steer-refused-1')), 1)
        sid_b = ready('steer bad', 'steer-bad-ref')
        status, view = steer(sid_b, 'steer-bad-1')
        self.assertEqual((view['state'], view['reason']), ('unknown', 'submission_unknown'))
        self.assertEqual(steer(sid_b, 'steer-bad-1')[1]['duplicate'], True)
        self.assertEqual(len(logged('steer-bad-1')), 1)
        sid_n = ready('steer harness no steer', 'busyplain-ref')
        status, view = steer(sid_n, 'steer-nosteer-1')
        self.assertEqual((view['state'], view['reason']), ('pending', 'harness_no_steer'))
        self.assertEqual(logged('steer-nosteer-1'), [])
        sid_h = named('steer http')
        bind(sid_h, 'steer-http-ref', 'probe-http-steer')
        self.assertEqual(optin(sid_h, agent='probe-http-steer')[1]['error'], 'unsupported_agent')
        status, view = steer(sid_h, 'steer-http-1', agent='probe-http-steer')
        self.assertEqual((view['state'], view['reason']), ('pending', 'unsupported'))
        self.assertEqual(logged('steer-http-1'), [])
        self.assertFalse(any(p.get('operation') == 'steerSession' for p, _ in self.received))
        self.stop(); self.start()
        status, view = steer(sid_happy, 'steer-happy-1')
        self.assertEqual((view['state'], view['duplicate']), ('accepted', True))
        self.assertEqual(len(logged('steer-happy-1')), 1)

    def test_655_untrusted_worker_session_gets_no_probe_resume_or_ack(self):
        # #655 check 1: a worker-delegated child naming another consented,
        # bound session is untrusted. Automatic resume must make zero
        # adapter calls and not ack; manual resume-once is 403.
        victim_sid = self._named_session('655 victim')
        parent_sid = self._named_session('655 attacker parent')
        self._bind_session(victim_sid, 'victim-655-ref')
        status, body = self.request('POST', '/v1/sessions/%s/resume-consent' % victim_sid,
                                    {'agentId': 'probe-stdio', 'enabled': True})
        self.assertEqual((status, body['enabled']), (200, True), body)
        release = Path(self.tmp.name) / '655-untrusted-release'
        result_file = Path(self.tmp.name) / '655-untrusted-result.json'
        lead = Path(self.tmp.name) / '655-untrusted-lead.py'
        lead.write_text('''import json, os, sys, time, urllib.request
json.load(sys.stdin)
req = urllib.request.Request(os.environ["AGENT_RELAY_URL"] + "/v1/tasks",
    data=json.dumps({"agentId": "echo", "input": "victim child", "sessionId": os.environ["TARGET_SESSION_ID"]}).encode(),
    headers={"Authorization": "Bearer " + os.environ["AGENT_RELAY_WORKER_TOKEN"], "Content-Type": "application/json"})
with urllib.request.urlopen(req) as response:
    child = json.load(response)
open(os.environ["LEAD_FILE"] + ".tmp", "w").write(json.dumps({"token": os.environ["AGENT_RELAY_WORKER_TOKEN"], "parent": os.environ["AGENT_RELAY_PARENT_TASK_ID"], "child": child["id"]}))
os.replace(os.environ["LEAD_FILE"] + ".tmp", os.environ["LEAD_FILE"])
while not os.path.exists(os.environ["LEAD_RELEASE"]):
    time.sleep(0.02)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": "lead done"}))
''')
        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        agents = json.loads(agents_path.read_text())
        agents['agents'].append({'id': 'untrusted-lead', 'type': 'stdio', 'command': sys.executable,
                                 'args': [str(lead)], 'delegateTo': ['echo'],
                                 'env': {'LEAD_FILE': str(result_file), 'LEAD_RELEASE': str(release),
                                         'TARGET_SESSION_ID': victim_sid}})
        agents_path.write_text(json.dumps(agents))
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '2'
        self.stop()
        self.start()
        root = self.submit('untrusted-lead', 'attack', sessionId=parent_sid)
        try:
            self._wait_for(lambda: result_file.exists(), 'untrusted lead delegation')
            info = json.loads(result_file.read_text())
            child_id = info['child']
            self.assertEqual(self.wait({'id': child_id})['status'], 'completed')
            # Bounded negative window: the automatic attempt runs right
            # after the child outcome is recorded, so a probe or resume
            # for the victim would have appeared within it.
            deadline = time.monotonic() + 1.0
            while time.monotonic() < deadline:
                self.assertEqual(self._entries(self.adapter_log, sessionId=victim_sid), [])
                time.sleep(.05)
            self.assertEqual(self._entries(self.resume_log, taskId=child_id), [])
            row = self._outcome_row(child_id)
            self.assertIsNotNone(row, 'child outcome missing')
            self.assertEqual((row[0], row[3]), ('completed', root['id']))
            self.assertIsNone(row[2], 'untrusted outcome was acknowledged')
            status, pending = self.request('GET', '/v1/outcomes/pending?limit=100', token=info['token'])
            self.assertEqual(status, 200, pending)
            self.assertIn('task-outcome:' + child_id, [r['eventId'] for r in pending['outcomes']])
            status, denied = self.request('POST', '/v1/sessions/%s/resume-once' % victim_sid,
                                          {'agentId': 'probe-stdio', 'taskId': child_id})
            self.assertEqual((status, denied), (403, {'error': 'untrusted_session'}))
            self.assertEqual(self._entries(self.adapter_log, sessionId=victim_sid), [])
            self.assertEqual(self._entries(self.resume_log, taskId=child_id), [])
            self.assertIsNone(self._outcome_row(child_id)[2])
        finally:
            release.write_text('go')
            self.wait(root)

    def test_655_dispatch_gate_prevents_launch_after_probe(self):
        # #655 check 2: a revocation/opt-out completing while the probe is
        # blocked must win over the later dispatch. The gated probe writes
        # a started marker and waits for release, bounded inside the 2s
        # probe timeout, so the race is synchronized by files.
        def run_async(fn):
            box = {}
            def target():
                try:
                    box['result'] = fn()
                except BaseException as exc:
                    box['error'] = exc
            thread = threading.Thread(target=target, daemon=True)
            thread.start()
            return thread, box

        def finish(thread, box):
            thread.join(timeout=8)
            self.assertFalse(thread.is_alive(), 'gated dispatch thread stuck')
            if 'error' in box:
                self.fail('gated dispatch raised: %r' % (box['error'],))
            return box['result']

        # (a) Resume: complete the task before binding so no automatic
        # attempt claims it, then revoke the binding during the probe.
        sid = self._named_session('655 gate resume')
        task = self.submit('probe-stdio', 'work', sessionId=sid)
        self.assertEqual(self.wait(task)['status'], 'completed')
        ref = 'gate-resume-655'
        self._set_probe(ref, 'gate-idle')
        self._bind_session(sid, ref)
        status, body = self.request('POST', '/v1/sessions/%s/resume-consent' % sid,
                                    {'agentId': 'probe-stdio', 'enabled': True})
        self.assertEqual((status, body['enabled']), (200, True), body)
        thread, box = run_async(lambda: self.request(
            'POST', '/v1/sessions/%s/resume-once' % sid,
            {'agentId': 'probe-stdio', 'taskId': task['id']}))
        self._wait_for(lambda: (self.probe_gate_dir / (ref + '.started')).exists(),
                       'gated resume probe start', timeout=5)
        status, revoked = self.request('POST', '/v1/sessions/%s/harness-bindings/probe-stdio/revoke' % sid, {})
        self.assertEqual((status, revoked['revoked']), (200, True), revoked)
        (self.probe_gate_dir / (ref + '.release')).write_text('go')
        status, view = finish(thread, box)
        self.assertEqual((status, view['state'], view['reason']), (200, 'pending', 'revoked'), view)
        self.assertEqual(self._entries(self.resume_log, taskId=task['id']), [])
        self.assertEqual([e for e in self._entries(self.adapter_log, harnessRef=ref)
                          if e.get('operation') == 'resumeSession'], [])
        self.assertTrue([e for e in self._entries(self.adapter_log, harnessRef=ref)
                         if e.get('operation') == 'probeSession'])
        self.assertIsNone(self._outcome_row(task['id'])[2])
        status, pending = self.request('GET', '/v1/outcomes/pending?limit=100')
        self.assertIn(task['id'], [r['taskId'] for r in pending['outcomes']])

        # (b) Steering: disable steering opt-in during a busy probe.
        sid2 = self._named_session('655 gate steer')
        ref2 = 'steer-gate-655'
        self._set_probe(ref2, 'gate-busy')
        self._bind_session(sid2, ref2, agent='probe-steer')
        status, body = self.request('POST', '/v1/sessions/%s/steering-opt-in' % sid2,
                                    {'agentId': 'probe-steer', 'enabled': True})
        self.assertEqual((status, body['enabled']), (200, True), body)
        event = 'steer-gate-655-event'
        thread, box = run_async(lambda: self.request(
            'POST', '/v1/sessions/%s/steer' % sid2,
            {'agentId': 'probe-steer', 'eventId': event, 'message': 'urgent update'}))
        self._wait_for(lambda: (self.probe_gate_dir / (ref2 + '.started')).exists(),
                       'gated steer probe start', timeout=5)
        status, body = self.request('POST', '/v1/sessions/%s/steering-opt-in' % sid2,
                                    {'agentId': 'probe-steer', 'enabled': False})
        self.assertEqual((status, body['enabled']), (200, False), body)
        (self.probe_gate_dir / (ref2 + '.release')).write_text('go')
        status, view = finish(thread, box)
        self.assertEqual((status, view['state'], view['reason'], view['fallback']),
                         (200, 'pending', 'no_consent', 'inbox'), view)
        self.assertEqual(self._entries(self.steer_log, eventId=event), [])
        self.assertEqual([e for e in self._entries(self.adapter_log, harnessRef=ref2)
                          if e.get('operation') == 'steerSession'], [])
        self.assertTrue([e for e in self._entries(self.adapter_log, harnessRef=ref2)
                         if e.get('operation') == 'probeSession'])

        # (c) Resume launch in flight: the dispatch gate must hold a
        # binding revocation until the launch settles, so revocation and
        # dispatch stay serialized (either order, never interleaved).
        sid3 = self._named_session('655 gate launch resume')
        task3 = self.submit('probe-stdio', 'work', sessionId=sid3)
        self.assertEqual(self.wait(task3)['status'], 'completed')
        ref3 = 'gatedresume-655'
        self._bind_session(sid3, ref3)
        status, body = self.request('POST', '/v1/sessions/%s/resume-consent' % sid3,
                                    {'agentId': 'probe-stdio', 'enabled': True})
        self.assertEqual((status, body['enabled']), (200, True), body)
        thread, box = run_async(lambda: self.request(
            'POST', '/v1/sessions/%s/resume-once' % sid3,
            {'agentId': 'probe-stdio', 'taskId': task3['id']}))
        self._wait_for(lambda: (self.probe_gate_dir / (ref3 + '.launch-started')).exists(),
                       'gated resume launch start', timeout=5)
        revoke_thread, revoke_box = run_async(lambda: self.request(
            'POST', '/v1/sessions/%s/harness-bindings/probe-stdio/revoke' % sid3, {}))
        time.sleep(.6)
        self.assertTrue(revoke_thread.is_alive(),
                        'revocation completed while the resume launch was in flight')
        (self.probe_gate_dir / (ref3 + '.launch-release')).write_text('go')
        status, view = finish(thread, box)
        self.assertEqual((status, view['state']), (200, 'accepted'), view)
        self.assertEqual(len(self._entries(self.resume_log, taskId=task3['id'])), 1)
        status, revoked = finish(revoke_thread, revoke_box)
        self.assertEqual((status, revoked['revoked']), (200, True), revoked)

        # (d) Steering launch in flight: disabling the steering opt-in
        # must likewise wait for the gated dispatch segment to settle.
        sid4 = self._named_session('655 gate launch steer')
        ref4 = 'steer-gated-655'
        self._set_probe(ref4, 'busy')
        self._bind_session(sid4, ref4, agent='probe-steer')
        status, body = self.request('POST', '/v1/sessions/%s/steering-opt-in' % sid4,
                                    {'agentId': 'probe-steer', 'enabled': True})
        self.assertEqual((status, body['enabled']), (200, True), body)
        event4 = 'steer-gated-655-event'
        thread, box = run_async(lambda: self.request(
            'POST', '/v1/sessions/%s/steer' % sid4,
            {'agentId': 'probe-steer', 'eventId': event4, 'message': 'urgent update'}))
        self._wait_for(lambda: (self.probe_gate_dir / (ref4 + '.launch-started')).exists(),
                       'gated steer launch start', timeout=5)
        optout_thread, optout_box = run_async(lambda: self.request(
            'POST', '/v1/sessions/%s/steering-opt-in' % sid4,
            {'agentId': 'probe-steer', 'enabled': False}))
        time.sleep(.6)
        self.assertTrue(optout_thread.is_alive(),
                        'steering opt-out completed while the steer launch was in flight')
        (self.probe_gate_dir / (ref4 + '.launch-release')).write_text('go')
        status, view = finish(thread, box)
        self.assertEqual((status, view['state'], view['duplicate']), (200, 'accepted', False), view)
        self.assertEqual(len(self._entries(self.steer_log, eventId=event4)), 1)
        status, body = finish(optout_thread, optout_box)
        self.assertEqual((status, body['enabled']), (200, False), body)

    def test_655_corrupt_ledger_fails_closed_and_never_replays(self):
        # #655 check 3: only a missing ledger loads empty. Malformed bytes
        # fail every ledger route with 500, stay untouched, and after the
        # valid bytes are restored, accepted/unknown triggers replay the
        # stored row with no second adapter launch.
        ledger = Path(self.tmp.name) / 'session_resume.json'

        def accepted(prompt):
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline:
                status, view = prompt()
                if (status, view.get('state')) == (200, 'accepted'):
                    return view
                time.sleep(.03)
            self.fail('resume never reached accepted: %r' % (view,))

        sid = self._named_session('655 ledger resume')
        self._bind_session(sid, 'ledger-resume-655-ref')
        self.assertEqual(self.request('POST', '/v1/sessions/%s/resume-consent' % sid,
                                      {'agentId': 'probe-stdio', 'enabled': True})[1]['enabled'], True)
        task = self.submit('probe-stdio', 'work', sessionId=sid)
        self.assertEqual(self.wait(task)['status'], 'completed')
        self._wait_for(lambda: self._entries(self.resume_log, taskId=task['id']), 'accepted resume launch')
        accepted(lambda: self.request('POST', '/v1/sessions/%s/resume-once' % sid,
                                      {'agentId': 'probe-stdio', 'taskId': task['id']}))
        self.assertEqual(len(self._entries(self.resume_log, taskId=task['id'])), 1)

        sid_u = self._named_session('655 ledger unknown')
        self._bind_session(sid_u, 'badresume-655-ref')
        self.assertEqual(self.request('POST', '/v1/sessions/%s/resume-consent' % sid_u,
                                      {'agentId': 'probe-stdio', 'enabled': True})[1]['enabled'], True)
        task_u = self.submit('probe-stdio', 'work', sessionId=sid_u)
        self.assertEqual(self.wait(task_u)['status'], 'completed')
        self._wait_for(lambda: self._entries(self.resume_log, taskId=task_u['id']), 'unknown resume launch')
        deadline = time.monotonic() + 8
        view = {}
        while view.get('state') != 'unknown' and time.monotonic() < deadline:
            _, view = self.request('POST', '/v1/sessions/%s/resume-once' % sid_u,
                                   {'agentId': 'probe-stdio', 'taskId': task_u['id']})
            time.sleep(.05)
        self.assertEqual(view.get('state'), 'unknown', view)
        self.assertEqual(len(self._entries(self.resume_log, taskId=task_u['id'])), 1)

        sid_s = self._named_session('655 ledger steer')
        self._bind_session(sid_s, 'steer-ledger-655-ref', agent='probe-steer')
        self.assertEqual(self.request('POST', '/v1/sessions/%s/steering-opt-in' % sid_s,
                                      {'agentId': 'probe-steer', 'enabled': True})[1]['enabled'], True)
        self._set_probe('steer-ledger-655-ref', 'busy')
        event = 'steer-ledger-655'
        accepted(lambda: self.request('POST', '/v1/sessions/%s/steer' % sid_s,
                                      {'agentId': 'probe-steer', 'eventId': event, 'message': 'update'}))
        self.assertEqual(len(self._entries(self.steer_log, eventId=event)), 1)

        original = ledger.read_bytes()
        corrupt = b'{655-corrupt'
        ledger.write_bytes(corrupt)

        def expect_unavailable(response):
            self.assertEqual(response, (500, {'error': 'session_ledger_unavailable'}))
            self.assertEqual(ledger.read_bytes(), corrupt)

        expect_unavailable(self.request('POST', '/v1/sessions/%s/resume-consent' % sid,
                                        {'agentId': 'probe-stdio', 'enabled': True}))
        expect_unavailable(self.request('POST', '/v1/sessions/%s/steering-opt-in' % sid_s,
                                        {'agentId': 'probe-steer', 'enabled': True}))
        expect_unavailable(self.request('POST', '/v1/sessions/%s/resume-once' % sid,
                                        {'agentId': 'probe-stdio', 'taskId': task['id']}))
        expect_unavailable(self.request('POST', '/v1/sessions/%s/resume-once' % sid_u,
                                        {'agentId': 'probe-stdio', 'taskId': task_u['id']}))
        expect_unavailable(self.request('POST', '/v1/sessions/%s/steer' % sid_s,
                                        {'agentId': 'probe-steer', 'eventId': event, 'message': 'update'}))
        self.assertEqual(len(self._entries(self.resume_log, taskId=task['id'])), 1)
        self.assertEqual(len(self._entries(self.resume_log, taskId=task_u['id'])), 1)
        self.assertEqual(len(self._entries(self.steer_log, eventId=event)), 1)

        self.stop()
        try:
            proc = subprocess.run([str(BIN), 'serve'], env=self.env, capture_output=True, text=True, timeout=10)
        except subprocess.TimeoutExpired:
            self.fail('daemon started with a malformed session ledger')
        self.assertNotEqual(proc.returncode, 0, proc.stderr)
        self.assertIn('session resume ledger', proc.stderr)
        self.assertEqual(ledger.read_bytes(), corrupt)

        ledger.write_bytes(original)
        self.start()
        accepted(lambda: self.request('POST', '/v1/sessions/%s/resume-once' % sid,
                                      {'agentId': 'probe-stdio', 'taskId': task['id']}))
        status, view = self.request('POST', '/v1/sessions/%s/resume-once' % sid_u,
                                    {'agentId': 'probe-stdio', 'taskId': task_u['id']})
        self.assertEqual((status, view['state']), (200, 'unknown'), view)
        status, view = self.request('POST', '/v1/sessions/%s/steer' % sid_s,
                                    {'agentId': 'probe-steer', 'eventId': event, 'message': 'update'})
        self.assertEqual((status, view['state'], view['duplicate']), (200, 'accepted', True), view)
        self.assertEqual(len(self._entries(self.resume_log, taskId=task['id'])), 1)
        self.assertEqual(len(self._entries(self.resume_log, taskId=task_u['id'])), 1)
        self.assertEqual(len(self._entries(self.steer_log, eventId=event)), 1)

    def test_655_every_ancestor_must_share_the_session_to_resume(self):
        # #655: a child planted in another session by a worker must not make
        # its own children trusted there, also after a restart.
        script = Path(self.tmp.name) / '655-chain.py'
        script.write_text('''import json, os, sys, urllib.request
json.load(sys.stdin)
body = {"agentId": os.environ["NEXT_AGENT"], "input": "hop"}
if os.environ.get("TARGET_FILE") and os.path.exists(os.environ["TARGET_FILE"]):
    body["sessionId"] = open(os.environ["TARGET_FILE"]).read()
req = urllib.request.Request(os.environ["AGENT_RELAY_URL"] + "/v1/tasks", data=json.dumps(body).encode(),
    headers={"Authorization": "Bearer " + os.environ["AGENT_RELAY_WORKER_TOKEN"], "Content-Type": "application/json"})
with urllib.request.urlopen(req) as response:
    child = json.load(response)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": child["id"]}))
''')
        target = Path(self.tmp.name) / '655-chain-target'
        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        agents = json.loads(agents_path.read_text())
        for ident, nxt, extra in (('hop-first', 'hop-second', {'TARGET_FILE': str(target)}),
                                  ('hop-second', 'echo', {})):
            agents['agents'].append({'id': ident, 'type': 'stdio', 'command': sys.executable,
                                     'args': [str(script)], 'delegateTo': [nxt],
                                     'env': dict(NEXT_AGENT=nxt, **extra)})
        agents_path.write_text(json.dumps(agents))
        self.stop()
        self.start()

        def chain(sid):
            first = self.wait(self.submit('hop-first', 'go', sessionId=sid))
            second = self.wait({'id': first['output'].strip()})
            last = self.wait({'id': second['output'].strip()})
            self.assertEqual(last['status'], 'completed', last)
            return last

        def resume(sid, task):
            return self.request('POST', '/v1/sessions/%s/resume-once' % sid,
                                {'agentId': 'probe-stdio', 'taskId': task['id']})

        def consented(sid, ref):
            self._bind_session(sid, ref)
            status, body = self.request('POST', '/v1/sessions/%s/resume-consent' % sid,
                                        {'agentId': 'probe-stdio', 'enabled': True})
            self.assertEqual(status, 200, body)

        own = self._named_session('655 own chain')
        legit = chain(own)
        self.assertEqual(legit['sessionId'], own)
        victim = self._named_session('655 chain victim')
        target.write_text(victim)
        planted = chain(self._named_session('655 chain attacker'))
        self.assertEqual(planted['sessionId'], victim)
        self.stop()
        self.start()
        consented(victim, 'chain-victim-ref')
        self.assertEqual(resume(victim, planted), (403, {'error': 'untrusted_session'}))
        self.assertEqual(self._entries(self.adapter_log, sessionId=victim), [])
        self.assertIsNone(self._outcome_row(planted['id'])[2])
        consented(own, 'chain-own-ref')
        status, view = resume(own, legit)
        self.assertEqual((status, view['state']), (200, 'accepted'), view)

    def test_655_task_admitted_during_resume_waits_for_it(self):
        sid = self._named_session('655 admission race')
        task = self.submit('probe-stdio', 'work', sessionId=sid)
        self.assertEqual(self.wait(task)['status'], 'completed')
        ref = 'gatedresume-admission'
        self._bind_session(sid, ref)
        status, body = self.request('POST', '/v1/sessions/%s/resume-consent' % sid,
                                    {'agentId': 'probe-stdio', 'enabled': True})
        self.assertEqual(status, 200, body)
        box = {}
        thread = threading.Thread(target=lambda: box.update(result=self.request(
            'POST', '/v1/sessions/%s/resume-once' % sid, {'agentId': 'probe-stdio', 'taskId': task['id']})))
        thread.start()
        try:
            self._wait_for(lambda: (self.probe_gate_dir / (ref + '.launch-started')).exists(),
                           'gated resume launch', timeout=5)
            late = self.submit('echo', 'late', sessionId=sid)
            # Admission itself and other sessions are not held up.
            self.assertEqual(self.wait(self.submit('echo', 'elsewhere'))['status'], 'completed')
            self.assertEqual(self.request('GET', '/v1/tasks/' + late['id'])[1]['status'], 'queued')
        finally:
            (self.probe_gate_dir / (ref + '.launch-release')).write_text('go')
            thread.join(timeout=8)
        self.assertEqual(box['result'][1]['state'], 'accepted', box)
        self.assertEqual(self.wait(late)['status'], 'completed')

    def test_655_unreadable_binding_store_fails_closed(self):
        sid = self._named_session('655 binding store')
        other = self._named_session('655 binding neighbour')
        task = self.submit('probe-stdio', 'work', sessionId=sid)
        self.assertEqual(self.wait(task)['status'], 'completed')
        ref = 'gate-binding-store'
        self._set_probe(ref, 'gate-idle')
        self._bind_session(sid, ref)
        self._bind_session(other, 'neighbour-ref')
        consent = ('POST', '/v1/sessions/%s/resume-consent' % sid, {'agentId': 'probe-stdio', 'enabled': True})
        resume = ('POST', '/v1/sessions/%s/resume-once' % sid, {'agentId': 'probe-stdio', 'taskId': task['id']})
        self.assertEqual(self.request(*consent)[0], 200)
        store = Path(self.tmp.name) / 'harness_sessions.json'
        good = store.read_bytes()

        # Corrupted between the claim and the dispatch: the claim is given back.
        box = {}
        thread = threading.Thread(target=lambda: box.update(result=self.request(*resume)))
        thread.start()
        self._wait_for(lambda: (self.probe_gate_dir / (ref + '.started')).exists(),
                       'gated resume probe start', timeout=5)
        store.write_bytes(b'{oops')
        (self.probe_gate_dir / (ref + '.release')).write_text('go')
        thread.join(timeout=8)
        self.assertEqual(box['result'][0], 500, box)

        half = json.dumps({'%s\x1fprobe-stdio' % sid: {'revision': 7}}).encode()
        for bad in (b'{oops', half):
            store.write_bytes(bad)
            calls = (
                ('POST', '/v1/sessions/%s/harness-bindings' % sid,
                 {'agentId': 'probe-stdio', 'harnessRef': ref, 'workspace': str(Path(self.tmp.name).resolve())}),
                ('POST', '/v1/sessions/%s/harness-bindings/probe-stdio/revoke' % sid, {}),
                ('GET', '/v1/sessions/%s/capability?agentId=probe-stdio' % sid, None),
                consent, resume)
            for call in calls:
                self.assertEqual(self.request(*call)[0], 500, (bad, call))
                self.assertEqual(store.read_bytes(), bad, call)
        self.assertEqual(self._entries(self.resume_log, taskId=task['id']), [])

        store.write_bytes(good)
        status, view = self.request(*resume)
        self.assertEqual((status, view['state']), (200, 'accepted'), view)
        self.assertEqual(self._capability(other)['revision'], 1)

    def test_655_stale_outcome_absent_from_pending_and_sse_replay(self):
        # #655 check 4: a completed child cancelled with its parent branch
        # is stale in the journal. Pending and SSE replay must omit it
        # (payloads stay the 5-field shape); legacy outcomes keep it.
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '3'
        self.stop()
        self.start()
        sid = self._named_session('655 stale')
        root = self.submit('cancel-branch', 'branch', sessionId=sid)
        self._wait_for(lambda: self.branch_file.exists(), 'cancel branch delegation')
        branch = json.loads(self.branch_file.read_text())
        quick_id = branch['quick']
        self.assertEqual(self.wait({'id': quick_id})['status'], 'completed')
        self.assertEqual(self.request('DELETE', '/v1/tasks/' + root['id'])[1]['status'], 'cancelled')
        self.assertEqual(self.wait(root)['status'], 'cancelled')
        row = self._outcome_row(quick_id)
        self.assertEqual(row, ('completed', 1, None, root['id']), row)

        # Owner-visible stale/fresh pair inserted after the real rows, so
        # the public owner replay surfaces are exercised directly: the
        # stale row sits before the fresh control in replay order.
        with sqlite3.connect(Path(self.tmp.name) / 'executions.sqlite3') as db:
            db.executemany(
                'INSERT INTO task_outcomes(id, taskId, delegator, status, finishedAt, notify, urgency, stale)'
                ' VALUES(?,?,?,?,?,?,?,?)',
                [('task-outcome:655-stale-owner', '655-stale-owner', 'owner', 'completed',
                  '2026-12-20T00:00:00.000Z', 'all', 'routine', 1),
                 ('task-outcome:655-fresh-owner', '655-fresh-owner', 'owner', 'completed',
                  '2026-12-20T00:00:00.000Z', 'all', 'routine', 0)])
            db.commit()

        status, pending = self.request('GET', '/v1/outcomes/pending?limit=100')
        self.assertEqual(status, 200, pending)
        pending_ids = [r['taskId'] for r in pending['outcomes']]
        self.assertNotIn('655-stale-owner', pending_ids)
        self.assertNotIn(quick_id, pending_ids)
        self.assertIn('655-fresh-owner', pending_ids)
        self.assertTrue(all(set(r) == {'eventId', 'taskId', 'delegator', 'status', 'finishedAt'}
                            for r in pending['outcomes']))

        status, legacy = self.request('GET', '/v1/outcomes')
        self.assertEqual(status, 200, legacy)
        by_task = {r['taskId']: r for r in legacy['outcomes']}
        self.assertEqual(by_task['655-stale-owner']['stale'], True)
        self.assertEqual(by_task['655-fresh-owner']['stale'], False)

        conn, response = self.open_stream()
        try:
            self.assertEqual(response.status, 200)
            seen = []
            for _ in range(10):
                frame = self.read_sse_event(response)
                self.assertIsNotNone(frame)
                seen.append(frame['data']['taskId'])
                if '655-fresh-owner' in seen:
                    break
            self.assertIn('655-fresh-owner', seen)
            self.assertNotIn('655-stale-owner', seen)
            self.assertNotIn(quick_id, seen)
        finally:
            self.close_stream(conn, response)

    def test_655_capability_agrees_with_steering_action(self):
        # #655 check 5: discovery canSteer is true only for an active,
        # non-revoked bound stdio session whose registry allows steering
        # and whose live probe matches and is busy. Compare each verdict
        # against the actual steer action and launch count.
        def opt_in(sid, agent='probe-steer'):
            return self.request('POST', '/v1/sessions/%s/steering-opt-in' % sid,
                                {'agentId': agent, 'enabled': True})

        def steer(sid, event, agent='probe-steer'):
            return self.request('POST', '/v1/sessions/%s/steer' % sid,
                                {'agentId': agent, 'eventId': event, 'message': 'update'})

        # Idle: probe says steer-capable but idle, so discovery and the
        # action both refuse with probe_idle and nothing launches.
        sid_idle = self._named_session('655 cap idle')
        self._bind_session(sid_idle, 'steer-cap-idle-655', agent='probe-steer')
        self.assertEqual(opt_in(sid_idle)[1]['enabled'], True)
        view = self._capability(sid_idle, 'probe-steer')
        self.assertEqual((view['state'], view['reason'], view['canResume'], view['canSteer']),
                         ('idle', 'ok', True, False), view)
        status, acted = steer(sid_idle, 'steer-cap-idle-655-event')
        self.assertEqual((status, acted['state'], acted['reason'], acted['fallback']),
                         (200, 'pending', 'probe_idle', 'inbox'), acted)
        self.assertEqual(self._entries(self.steer_log, eventId='steer-cap-idle-655-event'), [])

        # Eligible busy: discovery advertises steering and one POST fires
        # exactly one steerSession.
        sid_busy = self._named_session('655 cap busy')
        self._bind_session(sid_busy, 'steer-cap-busy-655', agent='probe-steer')
        self.assertEqual(opt_in(sid_busy)[1]['enabled'], True)
        self._set_probe('steer-cap-busy-655', 'busy')
        view = self._capability(sid_busy, 'probe-steer')
        self.assertEqual((view['state'], view['reason'], view['canResume'], view['canSteer']),
                         ('busy', 'probe_busy', False, True), view)
        status, acted = steer(sid_busy, 'steer-cap-busy-655-event')
        self.assertEqual((status, acted['state'], acted['duplicate'], acted['fallback']),
                         (200, 'accepted', False, None), acted)
        self.assertEqual(len(self._entries(self.steer_log, eventId='steer-cap-busy-655-event')), 1)

        # Relay-active tasks keep state busy/relay_busy and canResume
        # false, but canSteer still follows the matching busy probe.
        running = self.submit('slow', 'hold 655 session', sessionId=sid_busy)
        self.wait(running, ('running',))
        try:
            view = self._capability(sid_busy, 'probe-steer')
            self.assertEqual((view['state'], view['reason'], view['canResume'], view['canSteer'],
                              view['relayActiveTasks']),
                             ('busy', 'relay_busy', False, True, 1), view)
        finally:
            self.request('DELETE', '/v1/tasks/' + running['id'])
            self.wait(running)

        # Registry without canSteer: busy probe alone is not enough.
        sid_plain = self._named_session('655 cap plain')
        self._bind_session(sid_plain, 'steer-cap-plain-655')
        self._set_probe('steer-cap-plain-655', 'busy')
        view = self._capability(sid_plain)
        self.assertEqual((view['state'], view['reason'], view['canSteer']),
                         ('busy', 'probe_busy', False), view)
        self.assertEqual(opt_in(sid_plain, agent='probe-stdio')[1]['error'], 'policy_disabled')
        status, acted = steer(sid_plain, 'steer-cap-plain-655-event', agent='probe-stdio')
        self.assertEqual((status, acted['state'], acted['reason']), (200, 'pending', 'policy_disabled'), acted)
        self.assertEqual(self._entries(self.steer_log, eventId='steer-cap-plain-655-event'), [])

        # HTTP steering support never reaches an adapter steer call.
        sid_http = self._named_session('655 cap http')
        self._bind_session(sid_http, 'steer-cap-http-655', agent='probe-http-steer')
        view = self._capability(sid_http, 'probe-http-steer')
        self.assertEqual((view['canResume'], view['canSteer']), (True, False), view)
        self.assertEqual(opt_in(sid_http, agent='probe-http-steer')[1]['error'], 'unsupported_agent')
        status, acted = steer(sid_http, 'steer-cap-http-655-event', agent='probe-http-steer')
        self.assertEqual((status, acted['state'], acted['reason']), (200, 'pending', 'unsupported'), acted)
        self.assertFalse(any(p.get('operation') == 'steerSession' for p, _ in self.received))

        # Mismatched live probe: discovery and action both fail closed.
        sid_mm = self._named_session('655 cap mismatch')
        self._bind_session(sid_mm, 'steer-cap-mismatch-655', agent='probe-steer')
        self.assertEqual(opt_in(sid_mm)[1]['enabled'], True)
        self._set_probe('steer-cap-mismatch-655', 'mismatch')
        view = self._capability(sid_mm, 'probe-steer')
        self.assertEqual((view['state'], view['reason'], view['canResume'], view['canSteer']),
                         ('unknown', 'probe_mismatch', False, False), view)
        status, acted = steer(sid_mm, 'steer-cap-mismatch-655-event')
        self.assertEqual((status, acted['state'], acted['reason']), (200, 'pending', 'probe_mismatch'), acted)
        self.assertEqual(self._entries(self.steer_log, eventId='steer-cap-mismatch-655-event'), [])

    def test_655_eight_blocking_watches_do_not_starve_http(self):
        # #655 check 6: each resources/subscribe spawns a watch thread in
        # the MCP process that blocks in GET /v1/tasks/{id}?waitMs=10000,
        # occupying one daemon HTTP worker for up to 10s. Eight watches
        # filled the old 8-worker pool; the pool is now 8 ordinary plus
        # 16 watch workers, so ordinary requests stay prompt.
        import queue
        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        agents = json.loads(agents_path.read_text())
        next(a for a in agents['agents'] if a['id'] == 'slow')['args'] = ['-c', 'sleep 30; echo done655']
        agents_path.write_text(json.dumps(agents))
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '16'
        self.stop()
        self.start()
        tasks = [self.submit('slow', 'watch655-%d' % i) for i in range(8)]
        for task in tasks:
            self.wait(task, ('running',))
        mcp_env = {k: v for k, v in self.env.items()
                   if k not in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID')}
        proc = subprocess.Popen([str(BIN), 'mcp'], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, text=True, env=mcp_env, bufsize=1)
        inbox = queue.Queue()

        def pump():
            for line in proc.stdout:
                inbox.put(line.rstrip('\n'))

        threading.Thread(target=pump, daemon=True).start()

        def call(ident, method, params=None, timeout=8):
            request = {'jsonrpc': '2.0', 'id': ident, 'method': method}
            if params is not None:
                request['params'] = params
            proc.stdin.write(json.dumps(request) + '\n')
            proc.stdin.flush()
            deadline = time.monotonic() + timeout
            while time.monotonic() < deadline:
                try:
                    value = json.loads(inbox.get(timeout=max(.1, deadline - time.monotonic())))
                except queue.Empty:
                    self.fail('no MCP reply for %s id %s (mcp poll=%s)' % (method, ident, proc.poll()))
                if value.get('id') == ident:
                    return value
            self.fail('no MCP reply for id %s' % ident)

        def established():
            try:
                result = subprocess.run(['lsof', '-nP', '-a', '-p%d' % proc.pid,
                                         '-iTCP:%d' % self.port, '-sTCP:ESTABLISHED'],
                                        capture_output=True, text=True, timeout=5)
            except (OSError, subprocess.TimeoutExpired):
                return None
            if result.returncode != 0:
                return None
            return max(0, len(result.stdout.splitlines()) - 1)

        try:
            self.assertEqual(call(1, 'initialize', {})['result']['capabilities']['resources']['subscribe'], True)
            # A subscribe can occasionally stall in the daemon's connection
            # pool while watches cycle; resending the same subscribe is
            # safe (subscriptions dedupe by URI) and waits bounded per try.
            next_id = [10]
            for task in tasks:
                for _attempt in range(3):
                    ident = next_id[0]
                    next_id[0] += 1
                    try:
                        reply = call(ident, 'resources/subscribe', {'uri': 'relay://tasks/' + task['id']}, timeout=6)
                    except AssertionError:
                        continue
                    if reply.get('result') == {}:
                        break
                else:
                    self.fail('resources/subscribe never succeeded for task %s' % task['id'])
            # Poll observable state (the MCP process's established watch
            # connections) until the long polls are actually in flight.
            deadline = time.monotonic() + 5
            in_flight = False
            unavailable = False
            while time.monotonic() < deadline:
                count = established()
                if count is None:
                    unavailable = True
                    break
                if count >= 8:
                    in_flight = True
                    break
                time.sleep(.05)
            if unavailable:
                time.sleep(.3)  # lsof unavailable: bounded settle fallback
            else:
                self.assertTrue(in_flight, 'eight watch long-polls never established')
            started = time.monotonic()
            status, _ = self.request('GET', '/v1/status')
            self.assertEqual(status, 200)
            self.assertLess(time.monotonic() - started, 3, 'status starved by eight watches')
            started = time.monotonic()
            status, cancelled = self.request('DELETE', '/v1/tasks/' + tasks[0]['id'])
            self.assertEqual((status, cancelled['status']), (200, 'cancelled'), cancelled)
            self.assertLess(time.monotonic() - started, 3, 'cancel starved by eight watches')
        finally:
            try:
                proc.stdin.close()
            except Exception:
                pass
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
            proc.stdout.close()
            proc.stderr.close()
            for task in tasks:
                try:
                    self.request('DELETE', '/v1/tasks/' + task['id'])
                except Exception:
                    pass

    def _719h_slow_task(self, marker):
        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        agents = json.loads(agents_path.read_text())
        next(a for a in agents['agents'] if a['id'] == 'slow')['args'] = ['-c', 'sleep 30; echo done719h']
        agents_path.write_text(json.dumps(agents))
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '32'
        self.stop()
        self.start()
        task = self.submit('slow', marker)
        self.wait(task, ('running',))
        return task

    def _719h_established(self, pid):
        try:
            result = subprocess.run(['lsof', '-nP', '-a', '-p%d' % pid,
                                     '-iTCP:%d' % self.port, '-sTCP:ESTABLISHED'],
                                    capture_output=True, text=True, timeout=5)
        except (OSError, subprocess.TimeoutExpired):
            return None
        if result.returncode != 0:
            return 0
        return max(0, len(result.stdout.splitlines()) - 1)

    def _719h_watch(self, task_id, wait_ms, results, index):
        started = time.monotonic()
        conn = http.client.HTTPConnection('127.0.0.1', self.port, timeout=10)
        try:
            conn.request('GET', '/v1/tasks/%s?waitMs=%d' % (task_id, wait_ms),
                         headers={'Authorization': 'Bearer ' + TOKEN})
            response = conn.getresponse()
            body = json.loads(response.read() or b'{}')
            results[index] = (response.status, body.get('error'), time.monotonic() - started)
        except Exception as exc:  # noqa: BLE001 - recorded and asserted below
            results[index] = ('error:%s' % exc, None, time.monotonic() - started)
        finally:
            conn.close()

    def test_719h_24_watches_do_not_starve_status_or_cancel(self):
        # #719 P1-A: 24 simultaneous waitMs=4200 watches must not delay
        # ordinary requests. Baseline (352138b6) delayed /v1/status by
        # ~3.79s because all 24 threads shared one recv queue.
        task = self._719h_slow_task('watch719h')
        def thread_count():
            try:
                out = subprocess.run(['ps', '-M', '-p%d' % self.proc.pid],
                                     capture_output=True, text=True, timeout=5).stdout
                return max(0, len(out.splitlines()) - 1) if out else None
            except (OSError, subprocess.TimeoutExpired):
                return None
        threads_before = thread_count()
        results = {}
        threads = [threading.Thread(target=self._719h_watch,
                                    args=(task['id'], 4200, results, i), daemon=True)
                   for i in range(24)]
        for thread in threads:
            thread.start()
        # Poll observable state: watch connections established to the
        # server (16 admitted watches fill the cap pre- and post-fix).
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            count = self._719h_established(self.proc.pid)
            if count is not None and count >= 16:
                break
            time.sleep(.05)
        else:
            if count is not None:
                self.fail('only %d watch connections established' % count)
            time.sleep(.4)  # lsof unavailable fallback
        threads_during = thread_count()
        print('\n719h server threads before/during saturation: %s/%s' % (threads_before, threads_during))
        if threads_before is not None and threads_during is not None:
            # Growth is bounded by the admitted-watch pool (16), never by
            # the number of arriving watches (24 here).
            self.assertLessEqual(threads_during - threads_before, 20,
                                 'thread growth under saturation: %s -> %s' % (threads_before, threads_during))
        started = time.monotonic()
        status, _ = self.request('GET', '/v1/status')
        status_latency = time.monotonic() - started
        self.assertEqual(status, 200)
        print('719h status latency under 24 watches: %.3fs' % status_latency)
        self.assertLess(status_latency, 1.0, 'status starved by 24 watches')
        started = time.monotonic()
        status, cancelled = self.request('DELETE', '/v1/tasks/' + task['id'])
        cancel_latency = time.monotonic() - started
        self.assertEqual((status, cancelled['status']), (200, 'cancelled'), cancelled)
        print('719h cancel latency under saturation: %.3fs' % cancel_latency)
        self.assertLess(cancel_latency, 1.0, 'cancel starved by 24 watches')
        for thread in threads:
            thread.join(timeout=6)
        print('719h server threads after watches ended: %s' % (thread_count(),))
        self.assertEqual(len(results), 24, results)
        rejected = [r for r in results.values() if r[0] == 503]
        admitted = [r for r in results.values() if r[0] == 200]
        print('719h 24-watch outcomes: %d admitted, %d rejected-503, rejected=%s'
              % (len(admitted), len(rejected), rejected[:2]))
        self.assertEqual(len(admitted) + len(rejected), 24, results)
        self.assertGreaterEqual(len(rejected), 1, 'no backpressure above watch cap: %s' % (results,))
        for _, error, latency in rejected:
            self.assertEqual(error, 'watch_capacity_exceeded')
            self.assertLess(latency, 2.0, 'excess watch not rejected promptly')
        # Capacity is released after watches end: a fresh watch is admitted.
        task2 = self._719h_slow_task_end(task)
        # (task2 cleanup handled by tearDown process stop)

    def _719h_slow_task_end(self, task):
        status, _ = self.request('GET', '/v1/tasks/%s?waitMs=50' % task['id'])
        self.assertEqual(status, 200)
        return task

    def test_719h_two_mcp_clients_cannot_bypass_watch_cap(self):
        # #719 P1-A: the watch cap is server-side. Two MCP processes
        # subscribing to the same 10 running tasks (20 watches total)
        # must collectively stay within the server cap, and ordinary
        # requests must stay prompt.
        import queue
        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        agents = json.loads(agents_path.read_text())
        # Long sleep: subscribe retries below can take seconds, and a
        # subscribe to a finished task spawns no watch.
        next(a for a in agents['agents'] if a['id'] == 'slow')['args'] = ['-c', 'sleep 120; echo done719h-mcp']
        agents_path.write_text(json.dumps(agents))
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '32'
        self.stop()
        self.start()
        tasks = [self.submit('slow', 'mcp719h-%d' % i) for i in range(10)]
        for task in tasks:
            self.wait(task, ('running',))
        mcp_env = {k: v for k, v in self.env.items()
                   if k not in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID')}
        procs = []
        try:
            for client in range(2):
                proc = subprocess.Popen([str(BIN), 'mcp'], stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                        text=True, env=mcp_env, bufsize=1)
                procs.append(proc)
                inbox = queue.Queue()
                threading.Thread(target=lambda p=proc, q=inbox: [q.put(line.rstrip('\n')) for line in p.stdout],
                                 daemon=True).start()
                def call(ident, method, params=None, proc=proc, inbox=inbox):
                    request = {'jsonrpc': '2.0', 'id': ident, 'method': method}
                    if params is not None:
                        request['params'] = params
                    proc.stdin.write(json.dumps(request) + '\n')
                    proc.stdin.flush()
                    deadline = time.monotonic() + 6
                    while time.monotonic() < deadline:
                        try:
                            value = json.loads(inbox.get(timeout=max(.1, deadline - time.monotonic())))
                        except queue.Empty:
                            self.fail('no MCP reply for %s' % method)
                        if value.get('id') == ident:
                            return value
                    self.fail('no MCP reply for %s' % method)
                self.assertEqual(call(1, 'initialize', {})['result']['capabilities']['resources']['subscribe'], True)
                seen = []
                orig_call = call
                def call_logged(ident, method, params=None):
                    try:
                        reply = orig_call(ident, method, params)
                        seen.append((ident, method, 'ok'))
                        return reply
                    except AssertionError:
                        seen.append((ident, method, 'timeout'))
                        raise
                next_id = [100]
                for task in tasks:
                    # A subscribe can stall while watches cycle; resending
                    # the same subscribe is safe (dedupe by URI), as in
                    # test_655 above.
                    for _attempt in range(4):
                        ident = next_id[0]
                        next_id[0] += 1
                        try:
                            reply = call_logged(ident, 'resources/subscribe', {'uri': 'relay://tasks/' + task['id']})
                        except AssertionError:
                            continue
                        if reply.get('result') == {}:
                            break
                    else:
                        self.fail('resources/subscribe never succeeded; seen=%s poll=%s' % (seen, proc.poll()))
            # Poll observable state until the admitted watches are in
            # flight, then sample the collective established count on
            # the server process (both clients' watches terminate here).
            observed_max = 0
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                total = self._719h_established(self.proc.pid) or 0
                observed_max = max(observed_max, total)
                if total >= 14:
                    break
                time.sleep(.05)
            time.sleep(.5)
            total = self._719h_established(self.proc.pid) or 0
            observed_max = max(observed_max, total)
            print('\n719h two-MCP server established connections max: %d seen-tail=%s' % (observed_max, seen[-4:]))
            # 10 tasks x 2 clients = 20 MCP watches against a server cap
            # of 16. Proof the cap is server-side and collective: four
            # further direct watches must all be rejected promptly
            # instead of being admitted beside the MCP watches.
            self.assertGreaterEqual(observed_max, 14, 'MCP watches never established near cap')
            probe_results = {}
            probes = [threading.Thread(target=self._719h_watch,
                                       args=(tasks[0]['id'], 3000, probe_results, i), daemon=True)
                      for i in range(4)]
            for probe in probes:
                probe.start()
            for probe in probes:
                probe.join(timeout=5)
            print('719h probe watches under two MCP clients: %s' % (probe_results,))
            self.assertEqual(len(probe_results), 4, probe_results)
            for status, error, latency in probe_results.values():
                self.assertEqual((status, error), (503, 'watch_capacity_exceeded'), probe_results)
                self.assertLess(latency, 1.5, 'probe watch not rejected promptly')
            started = time.monotonic()
            status, _ = self.request('GET', '/v1/status')
            latency = time.monotonic() - started
            self.assertEqual(status, 200)
            print('719h status latency under two MCP clients: %.3fs' % latency)
            self.assertLess(latency, 1.0, 'status starved by MCP watches')
        finally:
            for proc in procs:
                try:
                    proc.stdin.close()
                except Exception:
                    pass
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
                proc.stdout.close()
                proc.stderr.close()
            for task in tasks:
                try:
                    self.request('DELETE', '/v1/tasks/' + task['id'])
                except Exception:
                    pass

    def test_719h2_slow_submissions_do_not_block_dispatcher(self):
        # #719 round 2 P1: slow-drip POST /v1/tasks bodies (large
        # Content-Length, headers + 1 byte, then hold) must be read off
        # the dispatcher by a bounded reader pool with a deadline.
        # On the base the dispatcher reads the body inline, so status,
        # healthz and cancel stall behind the first slow submission.
        self.env['AGENT_RELAY_BODY_READ_TIMEOUT_MS'] = '1500'
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '32'
        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        agents = json.loads(agents_path.read_text())
        next(a for a in agents['agents'] if a['id'] == 'slow')['args'] = ['-c', 'sleep 30; echo done719h2']
        agents_path.write_text(json.dumps(agents))
        self.stop()
        self.start()
        task = self.submit('slow', 'slow719h2')
        self.wait(task, ('running',))
        def thread_count():
            try:
                out = subprocess.run(['ps', '-M', '-p%d' % self.proc.pid],
                                     capture_output=True, text=True, timeout=5).stdout
                return max(0, len(out.splitlines()) - 1) if out else None
            except (OSError, subprocess.TimeoutExpired):
                return None
        threads_before = thread_count()
        sockets = []
        responses = {}
        try:
            opened_at = time.monotonic()
            headers = (
                'POST /v1/tasks HTTP/1.1\r\n'
                'Host: 127.0.0.1:%d\r\n'
                'Authorization: Bearer %s\r\n'
                'Content-Type: application/json\r\n'
                'Content-Length: 65536\r\n'
                'Connection: close\r\n\r\n' % (self.port, TOKEN)
            ).encode()
            for _index in range(64):
                sock = socket.create_connection(('127.0.0.1', self.port), timeout=5)
                sockets.append(sock)
                # tiny_http can queue connections that arrive together behind one
                # another (#808), which hid the 503s on a busy runner.
                time.sleep(.005)
            # Establish every connection before starting the body deadlines.
            for sock in sockets:
                sock.sendall(headers + b'x')
            # Stable synchronization: poll observable established
            # connections on the server process. Bounded pool (4
            # readers + 12 queued) accepts 16; the rest get 503.
            deadline = time.monotonic() + 3
            established = 0
            while time.monotonic() < deadline:
                established = self._719h_established(self.proc.pid) or 0
                if established >= 12:
                    break
                time.sleep(.05)
            print('\n719h2 established slow submissions: %d' % established)
            threads_during = thread_count()
            print('719h2 server threads before/during slow drip: %s/%s'
                  % (threads_before, threads_during))
            if threads_before is not None and threads_during is not None:
                # tiny_http spawns one thread per connection either way
                # for these clients, on base too; the submission-reader pool
                # adds a fixed 4. Allow two more for transient service work.
                self.assertLessEqual(threads_during - threads_before, len(sockets) + 6,
                                     'reader threads unbounded: %s -> %s'
                                     % (threads_before, threads_during))
            started = time.monotonic()
            status, _ = self.request('GET', '/v1/status')
            status_latency = time.monotonic() - started
            self.assertEqual(status, 200)
            print('719h2 status latency under slow drip: %.3fs' % status_latency)
            self.assertLess(status_latency, 1.0, 'status starved by slow submissions')
            started = time.monotonic()
            status, _ = self.request('GET', '/healthz')
            health_latency = time.monotonic() - started
            self.assertEqual(status, 200)
            print('719h2 healthz latency under slow drip: %.3fs' % health_latency)
            self.assertLess(health_latency, 1.0, 'healthz starved by slow submissions')
            started = time.monotonic()
            status, cancelled = self.request('DELETE', '/v1/tasks/' + task['id'])
            cancel_latency = time.monotonic() - started
            self.assertEqual((status, cancelled['status']), (200, 'cancelled'), cancelled)
            print('719h2 cancel latency under slow drip: %.3fs' % cancel_latency)
            self.assertLess(cancel_latency, 1.0, 'cancel starved by slow submissions')
            # Deadline cleanup: hold the sockets open past the 1.5s
            # body deadline. Admitted slow reads must end with a 408
            # (or EOF after it); over-capacity ones already got 503.
            while time.monotonic() < opened_at + 2.0:
                time.sleep(.05)
            poll_deadline = time.monotonic() + 6
            closed = set()
            while time.monotonic() < poll_deadline:
                for index, sock in enumerate(sockets):
                    if index in closed:
                        continue
                    sock.settimeout(.05)
                    try:
                        data = sock.recv(4096)
                    except (socket.timeout, BlockingIOError):
                        continue
                    except OSError:
                        data = b''
                    if data:
                        responses[index] = (responses.get(index) or b'') + data
                    else:
                        responses.setdefault(index, b'')
                        closed.add(index)
                blob = b''.join(responses.values())
                if b'body_read_timeout' in blob and b'submission_capacity_exceeded' in blob:
                    break
                time.sleep(.05)
            blob = b''.join(responses.values())
            print('719h2 slow responses: %d sockets answered, 408=%d 503=%d EOF=%d'
                  % (len(responses), blob.count(b'408'), blob.count(b'503'),
                     sum(1 for d in responses.values() if d == b'')))
            self.assertIn(b'408', blob, 'no body-read deadline response: %r' % (blob[:200],))
            self.assertIn(b'503', blob, 'no submission backpressure response: %r' % (blob[:200],))
            self.assertIn(b'body_read_timeout', blob)
            self.assertIn(b'submission_capacity_exceeded', blob)
        finally:
            for sock in sockets:
                try:
                    sock.close()
                except OSError:
                    pass
        # Readers are free again: a fresh fast submission completes.
        fast = self.submit('echo', 'after-slow719h2')
        self.wait(fast, ('completed',))
        # tiny_http idle connection-pool threads retire after ~5s
        # idle, so poll for decay instead of sampling instantly.
        threads_after = thread_count()
        print('719h2 server threads after slow drip ended: %s' % (threads_after,))
        if threads_before is not None:
            decay_deadline = time.monotonic() + 8
            while time.monotonic() < decay_deadline:
                threads_after = thread_count()
                if threads_after is None or threads_after - threads_before <= 8:
                    break
                time.sleep(.25)
            print('719h2 server threads after decay poll: %s' % (threads_after,))
            if threads_after is not None:
                self.assertLessEqual(threads_after - threads_before, 8,
                                     'threads leaked after slow drip: %s -> %s'
                                     % (threads_before, threads_after))

    @unittest.skipUnless(sys.platform.startswith('linux'), 'tiny_http burst regression is Linux-specific')
    def test_808_fast_connections_answer_during_simultaneous_slow_burst(self):
        # #808: connections accepted together must not queue behind slow
        # request bodies. The fast half of the burst must be served promptly.
        self.env['AGENT_RELAY_BODY_READ_TIMEOUT_MS'] = '4000'
        self.stop()
        self.start()

        slow_count = 32
        fast_count = 32
        burst_count = slow_count + fast_count
        sockets = [None] * burst_count
        burst_barrier = threading.Barrier(burst_count)
        slow_errors = {}
        fast_results = {}

        slow_request = (
            'POST /v1/tasks HTTP/1.1\r\n'
            'Host: 127.0.0.1:%d\r\n'
            'Authorization: Bearer %s\r\n'
            'Content-Type: application/json\r\n'
            'Content-Length: 65536\r\n'
            'Connection: close\r\n\r\n'
        ) % (self.port, TOKEN)
        fast_request = (
            'GET /healthz HTTP/1.1\r\n'
            'Host: 127.0.0.1:%d\r\n'
            'Connection: close\r\n\r\n'
        ) % self.port

        def run_connection(index):
            started = time.monotonic()
            try:
                burst_barrier.wait(timeout=5)
                started = time.monotonic()
                conn = socket.create_connection(('127.0.0.1', self.port), timeout=5)
                sockets[index] = conn
                if index < slow_count:
                    conn.sendall(slow_request.encode() + b'{')
                    slow_errors[index] = None
                    return
                conn.settimeout(1.0)
                conn.sendall(fast_request.encode())
                response = http.client.HTTPResponse(conn)
                response.begin()
                body = response.read()
                fast_results[index] = (response.status, body, time.monotonic() - started)
            except Exception as exc:  # noqa: BLE001 - collected and asserted below
                if index < slow_count:
                    slow_errors[index] = exc
                else:
                    fast_results[index] = (None, exc, time.monotonic() - started)

        threads = [threading.Thread(target=run_connection, args=(i,), daemon=True)
                   for i in range(burst_count)]
        try:
            for thread in threads:
                thread.start()
            burst_started = time.monotonic()
            deadline = burst_started + 1.5
            for thread in threads:
                thread.join(timeout=max(0, deadline - time.monotonic()))
            self.assertEqual(len(slow_errors), slow_count,
                             'only %d/%d slow submissions sent: %s'
                             % (len(slow_errors), slow_count, slow_errors))
            self.assertTrue(all(error is None for error in slow_errors.values()),
                            'slow submission send failed: %s' % slow_errors)
            self.assertEqual(len(fast_results), fast_count,
                             'only %d/%d fast connections replied within deadline'
                             % (len(fast_results), fast_count))
            for index, (status, body, latency) in fast_results.items():
                self.assertEqual(status, 200, 'fast connection %d response status: %s' % (index, status))
                self.assertLess(latency, 1.0,
                                'fast connection %d waited %.3fs behind slow burst' % (index, latency))
        finally:
            for conn in sockets:
                if conn is not None:
                    try:
                        conn.close()
                    except OSError:
                        pass

    def test_655_unread_sse_client_releases_stream_permit_at_deadline(self):
        # #655 check 7: a client that never reads fills the socket with
        # replay frames and blocks the writer thread. The stream must
        # still end at its short max age and release its per-recipient
        # permit (cap 1) so a replacement stream is accepted promptly;
        # the old code held the permit on the blocked write indefinitely.
        self.env.update(AGENT_RELAY_STREAM_MAX_AGE_MS='900', AGENT_RELAY_STREAM_MAX_PER_RECIPIENT='1',
                        AGENT_RELAY_STREAM_POLL_MS='10', AGENT_RELAY_STREAM_HEARTBEAT_MS='100')
        self.stop()
        self.start()
        with sqlite3.connect(Path(self.tmp.name) / 'executions.sqlite3') as db:
            db.executemany(
                'INSERT INTO task_outcomes(id, taskId, delegator, status, finishedAt, notify, urgency, stale)'
                ' VALUES(?,?,?,?,?,?,?,0)',
                [('task-outcome:655-sse-%d' % i, '655-sse-%d' % i, 'owner', 'completed',
                  '2026-12-20T00:00:00.000Z', 'all', 'routine') for i in range(20000)])
            db.commit()
        conn = response = replacement = None
        try:
            started = time.monotonic()
            conn, response = self.open_stream()
            self.assertEqual(response.status, 200)
            # Deliberately never read the body: the server fills the
            # socket send buffer with replay frames and blocks writing.
            deadline = started + 6
            accepted = False
            while time.monotonic() < deadline:
                repl_conn, repl_response = self.open_stream()
                replacement = (repl_conn, repl_response)
                if repl_response.status == 200:
                    accepted = True
                    break
                self.close_stream(repl_conn, repl_response)
                replacement = None
                time.sleep(.05)
            self.assertTrue(accepted, 'replacement stream never accepted after SSE deadline')
            self.assertLess(time.monotonic() - started, 4,
                            'replacement stream accepted too late after max age')
        finally:
            if replacement is not None:
                self.close_stream(*replacement)
            if conn is not None:
                self.close_stream(conn, response)

    @unittest.skipUnless(shutil.which('lsof'), 'resource reclamation is measured with lsof')
    def test_655_stalled_sse_writers_are_reclaimed_at_deadline(self):
        # #719 P2-C: a client that stops reading must not keep a writer
        # thread or socket alive past the stream deadline. Repeatedly
        # stall a stream past its max age with the client still connected
        # and unread; the server-side threads/established sockets must
        # return to baseline every iteration, ordinary requests must stay
        # responsive, and a reconnect with Last-Event-ID must replay.
        self.env.update(AGENT_RELAY_STREAM_MAX_AGE_MS='300', AGENT_RELAY_STREAM_MAX_PER_RECIPIENT='1',
                        AGENT_RELAY_STREAM_POLL_MS='10', AGENT_RELAY_STREAM_HEARTBEAT_MS='100')
        self.stop()
        self.start()
        pid = self.proc.pid

        def threads():
            status = Path('/proc') / str(pid) / 'status'
            if status.exists():
                for line in status.read_text().splitlines():
                    if line.startswith('Threads:'):
                        return int(line.split()[1])
            out = subprocess.run(['ps', '-M', '-p', str(pid)], capture_output=True, text=True).stdout
            return out.count('\n') - 1

        def established():
            out = subprocess.run(['lsof', '-p', str(pid), '-a', '-iTCP', '-sTCP:ESTABLISHED', '-Fn'],
                               capture_output=True, text=True).stdout
            return sum(1 for line in out.splitlines() if line.startswith('n'))

        def reclaimed(base_threads, base_established):
            return established() <= base_established and threads() <= base_threads + 2

        with sqlite3.connect(Path(self.tmp.name) / 'executions.sqlite3') as db:
            db.executemany(
                'INSERT INTO task_outcomes(id, taskId, delegator, status, finishedAt, notify, urgency, stale)'
                ' VALUES(?,?,?,?,?,?,?,0)',
                [('task-outcome:655-reclaim-%d' % i, '655-reclaim-%d' % i, 'owner', 'completed',
                  '2026-12-20T00:00:00.000Z', 'all', 'routine') for i in range(20000)])
            db.commit()
        time.sleep(.3)
        base_threads, base_established = threads(), established()
        for iteration in range(16):
            conn = response = None
            try:
                conn, response = self.open_stream()
                self.assertEqual(response.status, 200)
                # Never read: server replay fills the socket and blocks.
                deadline = time.monotonic() + 6
                while time.monotonic() < deadline and not reclaimed(base_threads, base_established):
                    time.sleep(.05)
                self.assertTrue(
                    reclaimed(base_threads, base_established),
                    'iteration %d: stalled writer not reclaimed at deadline '
                    '(threads=%d base=%d, established=%d base=%d)'
                    % (iteration, threads(), base_threads, established(), base_established))
                if iteration == 0:
                    started = time.monotonic()
                    status, _ = self.request('GET', '/v1/status')
                    self.assertEqual(status, 200)
                    self.assertLess(time.monotonic() - started, 2,
                                    'ordinary request slow during stalled stream')
            finally:
                if conn is not None:
                    self.close_stream(conn, response)
        # Legitimate reconnect: Last-Event-ID resumes after the last frame.
        conn, response = self.open_stream()
        try:
            self.assertEqual(response.status, 200)
            first = self.read_sse_event(response)
            self.assertIsNotNone(first)
            self.assertIsNotNone(first['id'])
            first_task = first['data']['taskId']
        finally:
            self.close_stream(conn, response)
        reconnect_deadline = time.monotonic() + 2
        while True:
            conn, response = self.open_stream(last_event_id=first['id'])
            if response.status == 200:
                break
            status = response.status
            body = json.loads(response.read()) if status == 429 else None
            self.close_stream(conn, response)
            self.assertEqual(status, 429, body)
            self.assertEqual(body, {'error': 'stream_limit'})
            remaining = reconnect_deadline - time.monotonic()
            if remaining <= 0:
                self.fail('stream permit was not reclaimed for reconnect within 2s')
            time.sleep(min(.05, remaining))
        try:
            # Replay is inclusive of the cursor row (clients dedup by
            # eventId): the same frame comes first, then the next row.
            second = self.read_sse_event(response)
            self.assertIsNotNone(second)
            self.assertEqual(second['data']['taskId'], first_task)
            third = self.read_sse_event(response)
            self.assertIsNotNone(third)
            self.assertNotEqual(third['id'], first['id'])
            self.assertGreater(int(third['data']['taskId'].rsplit('-', 1)[1]),
                               int(first_task.rsplit('-', 1)[1]))
        finally:
            self.close_stream(conn, response)

    def test_719h2_stream_rejected_when_cancellation_unavailable(self):
        # #719h2 P2-C2: when the stream cancellation socket cannot be
        # established (forced here via the fail-closed test seam), the
        # stream must be rejected with 503 stream_unavailable BEFORE a
        # writer is spawned or a stream permit is consumed, instead of
        # being accepted uncancellable with an unbounded join fallback.
        # Cap is 1 per recipient: three rejections in a row (never 429)
        # prove no rejection held a permit. Auth still wins first (401).
        self.env.update(AGENT_RELAY_STREAM_FORCE_CANCEL_MISSING='1',
                        AGENT_RELAY_STREAM_MAX_AGE_MS='900', AGENT_RELAY_STREAM_MAX_PER_RECIPIENT='1',
                        AGENT_RELAY_STREAM_POLL_MS='10', AGENT_RELAY_STREAM_HEARTBEAT_MS='100')
        self.stop()
        self.start()
        status, body = self.stream_error(token='wrong-token')
        self.assertEqual(status, 401)
        self.assertEqual(body, {'error': 'unauthorized'})
        for attempt in range(3):
            status, body = self.stream_error()
            self.assertEqual(status, 503, 'attempt %d: %r' % (attempt, body))
            self.assertEqual(body['error'], 'stream_unavailable', body)
            self.assertIn('cancellation', body['message'])
        # With the seam off, a normal stream is accepted again: the
        # rejections above left no permit or writer behind.
        self.env.pop('AGENT_RELAY_STREAM_FORCE_CANCEL_MISSING')
        self.stop()
        self.start()
        conn, response = self.open_stream()
        try:
            self.assertEqual(response.status, 200)
            frame = self.read_sse_frame(response)
            self.assertIsNotNone(frame)
        finally:
            self.close_stream(conn, response)

    def test_async_coordination_end_to_end(self):
        # Synthetic end-to-end scenario (#636) over the real native APIs: a
        # lead delegates alpha+beta through MCP, keeps working with zero
        # status polls, gets one URI-only hint for alpha, reads it once, and
        # an authorized idle session resumes once. Beta is cancelled and
        # never restarts. A worker question is answered and resolved. After
        # a disconnect + daemon restart the unacked outcomes replay over
        # pending and SSE, a tools-only client reads gamma once, and acks
        # persist. HTTP and file waits below are fixture sync by this test
        # harness, not lead-model status checks; only MCP transcripts count.
        import queue
        control = Path(self.tmp.name) / 'e2e-control'
        control.mkdir()
        gated = Path(self.tmp.name) / 'e2e-gated.py'
        gated.write_text('''import json, os, sys, time
req = json.load(sys.stdin)
gate = req["task"]["input"].split()[0]
ctl = os.environ["E2E_CONTROL_DIR"]
with open(os.path.join(ctl, gate + ".started"), "w") as f:
    f.write(req["task"]["id"])
while not os.path.exists(os.path.join(ctl, gate + ".release")):
    time.sleep(0.02)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": "done-" + gate + " SECRET_OUTPUT_" + gate}))
''')
        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        agents = json.loads(agents_path.read_text())
        agents['agents'].append({'id': 'e2e-gated', 'type': 'stdio', 'command': sys.executable,
                                 'args': [str(gated)], 'env': {'E2E_CONTROL_DIR': str(control)}})
        agents_path.write_text(json.dumps(agents))
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '4'
        self.stop()
        self.start()
        workspace = str(Path(self.tmp.name).resolve())

        def fixture_wait(predicate, what):
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline:
                if predicate():
                    return
                time.sleep(.02)
            self.fail('fixture sync timed out waiting for ' + what)

        def started(gate):
            path = control / (gate + '.started')
            return path.exists() and bool(path.read_text().strip())

        def release(gate):
            (control / (gate + '.release')).write_text('go')

        def pending_ids():
            status, body = self.request('GET', '/v1/outcomes/pending?limit=100')
            self.assertEqual(status, 200, body)
            return [row['eventId'] for row in body['outcomes']]

        def log_entries(path, key, value):
            if not path.exists():
                return []
            return [e for e in (json.loads(line) for line in path.read_text().splitlines()) if e.get(key) == value]

        # Team setup through the owner HTTP API: a minted worker-participant
        # token stands in for the synthetic worker harness, a bystander
        # token covers the denied reply path.
        status, created = self.request('POST', '/v1/teams', {
            'objective': 'E2E coordination',
            'participants': [{'id': 'worker', 'agentId': 'echo'}, {'id': 'bystander', 'agentId': 'echo'}]})
        self.assertEqual(status, 201, created)
        team_id = created['team']['id']
        status, assigned = self.request('POST', '/v1/teams/%s/assignments' % team_id,
                                        {'participantId': 'worker', 'assignment': 'E2E work'})
        self.assertEqual(status, 200, assigned)
        assignment_id = assigned['team']['assignments'][0]['id']

        def mint(participant):
            status, body = self.request('POST', '/v1/teams/%s/credentials' % team_id, {'participantId': participant})
            self.assertEqual(status, 201, body)
            return body['token']

        worker_token, bystander_token = mint('worker'), mint('bystander')

        # Lead session bound to the probe harness with resume consent, before
        # alpha is delegated, so its completion can resume it exactly once.
        status, session = self.request('POST', '/v1/sessions', {'name': 'e2e lead'})
        self.assertEqual(status, 201, session)
        sid = session['sessionId']
        status, bound = self.request('POST', '/v1/sessions/%s/harness-bindings' % sid,
                                     {'agentId': 'probe-stdio', 'harnessRef': 'e2e-ref', 'workspace': workspace})
        self.assertEqual(status, 201, bound)
        status, consent = self.request('POST', '/v1/sessions/%s/resume-consent' % sid,
                                       {'agentId': 'probe-stdio', 'enabled': True})
        self.assertEqual((status, consent['enabled']), (200, True), consent)

        # Interactive owner MCP: the transcript holds every lead-model request.
        mcp_env = {k: v for k, v in self.env.items()
                   if k not in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID')}
        proc = subprocess.Popen([str(BIN), 'mcp'], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, text=True, env=mcp_env, bufsize=1)
        inbox_lines = queue.Queue()

        def pump():
            for line in proc.stdout:
                inbox_lines.put(line.rstrip('\n'))

        threading.Thread(target=pump, daemon=True).start()
        transcript, notifications = [], []

        def send(obj):
            transcript.append(obj)
            proc.stdin.write(json.dumps(obj) + '\n')
            proc.stdin.flush()

        def read_obj(timeout=8):
            raw = inbox_lines.get(timeout=timeout)
            value = json.loads(raw)
            if value.get('method') == 'notifications/resources/updated':
                notifications.append((raw, value))
            return value

        def call(ident, method, params=None):
            request = {'jsonrpc': '2.0', 'id': ident, 'method': method}
            if params is not None:
                request['params'] = params
            send(request)
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline:
                value = read_obj(max(0.1, deadline - time.monotonic()))
                if value.get('id') == ident:
                    return value
            self.fail('no MCP reply for id %s' % ident)

        def tool(ident, name, arguments):
            reply = call(ident, 'tools/call', {'name': name, 'arguments': arguments})
            self.assertNotIn('error', reply, reply)
            return reply['result']

        def polls():
            return [r for r in transcript if r['method'] == 'tools/call'
                    and r['params']['name'] in ('get_task', 'wait_task', 'list_tasks')]

        try:
            init = call(1, 'initialize', {})
            self.assertEqual(init['result']['capabilities']['resources']['subscribe'], True)
            alpha = tool(2, 'delegate', {'agentId': 'e2e-gated', 'input': 'alpha SECRET_PROMPT_ALPHA',
                                         'sessionId': sid, 'requestId': 'e2e-alpha'})
            alpha_id = alpha['structuredContent']['id']
            alpha_uri = 'relay://tasks/' + alpha_id
            link = next(item for item in alpha['content'] if item['type'] == 'resource_link')
            self.assertEqual(link['uri'], alpha_uri)
            beta = tool(3, 'delegate', {'agentId': 'e2e-gated', 'input': 'beta SECRET_PROMPT_BETA',
                                        'requestId': 'e2e-beta'})
            beta_id = beta['structuredContent']['id']
            self.assertNotEqual(alpha_id, beta_id)
            self.assertEqual(call(4, 'resources/subscribe', {'uri': alpha_uri})['result'], {})
            self.assertEqual(call(5, 'resources/subscribe', {'uri': alpha_uri})['result'], {})
            # The lead keeps working while both jobs run: unrelated requests only.
            tool(6, 'list_agents', {})
            self.assertEqual(call(7, 'ping')['result'], {})
            self.assertEqual(polls(), [])
            fixture_wait(lambda: started('alpha') and started('beta'), 'both jobs started')
            self.assertEqual(polls(), [])  # fixture sync above is not a lead check

            # The worker asks, a bystander is denied, the lead answers and
            # resolves the question, and a second answer is refused.
            status, sent = self.request('POST', '/v1/teams/%s/messages' % team_id, {
                'recipientId': 'lead', 'body': 'Which version SECRET_QUESTION?',
                'kind': 'question', 'assignmentId': assignment_id}, token=worker_token)
            self.assertEqual(status, 200, sent)
            question = next(e for e in sent['team']['events'] if e['body'] == 'Which version SECRET_QUESTION?')
            status, denied = self.request('POST', '/v1/teams/%s/messages' % team_id, {
                'recipientId': 'worker', 'body': 'Bystander answer', 'replyTo': question['id']}, token=bystander_token)
            self.assertEqual((status, denied['error']), (403, 'not_reply_recipient'), denied)
            status, answered = self.request('POST', '/v1/teams/%s/messages' % team_id, {
                'recipientId': 'worker', 'body': 'Use v2', 'replyTo': question['id']})
            self.assertEqual(status, 200, answered)
            status, body = self.request('POST', '/v1/teams/%s/messages' % team_id, {
                'recipientId': 'worker', 'body': 'Second answer', 'replyTo': question['id']})
            self.assertEqual((status, body['error']), (409, 'request_resolved'), body)
            status, reqs = self.request('GET', '/v1/teams/%s/requests' % team_id)
            self.assertEqual((status, reqs.get('requests')), (200, []), reqs)

            # Release alpha: exactly one URI-only hint, still zero lead polls,
            # then exactly one authorized read of the result.
            release('alpha')
            deadline = time.monotonic() + 8
            while not notifications and time.monotonic() < deadline:
                try:
                    read_obj(max(0.1, deadline - time.monotonic()))
                except queue.Empty:
                    break
            self.assertEqual(len(notifications), 1, notifications)
            raw_notice, notice = notifications[0]
            self.assertEqual(notice, {'jsonrpc': '2.0', 'method': 'notifications/resources/updated',
                                      'params': {'uri': alpha_uri}})
            for secret in ('SECRET', TOKEN, 'done-alpha'):
                self.assertNotIn(secret, raw_notice)
            self.assertEqual(polls(), [])
            read = call(8, 'resources/read', {'uri': alpha_uri})
            task = json.loads(read['result']['contents'][0]['text'])
            self.assertEqual((task['id'], task['status']), (alpha_id, 'completed'))
            self.assertNotIn('input', task)
            self.assertIn('done-alpha', task['output'])
            reads = [r for r in transcript if r['method'] == 'resources/read' and r['params']['uri'] == alpha_uri]
            self.assertEqual(len(reads), 1)
            # A stable requestId replay creates no duplicate task.
            replay = tool(9, 'delegate', {'agentId': 'e2e-gated', 'input': 'alpha SECRET_PROMPT_ALPHA',
                                          'sessionId': sid, 'requestId': 'e2e-alpha'})
            self.assertEqual(replay['structuredContent']['id'], alpha_id)

            # The authorized idle session resumed once (automatic on
            # completion) and that resume acknowledged alpha's outcome.
            fixture_wait(lambda: log_entries(self.resume_log, 'taskId', alpha_id), 'automatic resume of alpha')
            self.assertEqual(log_entries(self.resume_log, 'taskId', alpha_id)[0]['triggerId'],
                             'task-outcome:' + alpha_id)
            deadline = time.monotonic() + 8
            view = {}
            while view.get('state') != 'accepted' and time.monotonic() < deadline:
                status, view = self.request('POST', '/v1/sessions/%s/resume-once' % sid,
                                            {'agentId': 'probe-stdio', 'taskId': alpha_id})
                time.sleep(.05)
            self.assertEqual((status, view['state']), (200, 'accepted'), view)
            status, view = self.request('POST', '/v1/sessions/%s/resume-once' % sid,
                                        {'agentId': 'probe-stdio', 'taskId': alpha_id})
            self.assertEqual(view['state'], 'accepted', view)
            self.assertEqual(len(log_entries(self.resume_log, 'taskId', alpha_id)), 1)
            fixture_wait(lambda: 'task-outcome:' + alpha_id not in pending_ids(), 'alpha acked by resume')

            # Opt-in steering for the same event accepts once, then duplicates.
            status, steer_session = self.request('POST', '/v1/sessions', {'name': 'e2e steer'})
            self.assertEqual(status, 201, steer_session)
            steer_sid = steer_session['sessionId']
            self.assertEqual(self.request('POST', '/v1/sessions/%s/harness-bindings' % steer_sid,
                                          {'agentId': 'probe-steer', 'harnessRef': 'steer-e2e-ref',
                                           'workspace': workspace})[0], 201)
            self.assertEqual(self.request('POST', '/v1/sessions/%s/steering-opt-in' % steer_sid,
                                          {'agentId': 'probe-steer', 'enabled': True})[1]['enabled'], True)
            ctl = json.loads(self.probe_control.read_text())
            ctl['steer-e2e-ref'] = 'busy'
            self.probe_control.write_text(json.dumps(ctl))
            steer_body = {'agentId': 'probe-steer', 'eventId': 'task-outcome:' + alpha_id,
                          'message': 'alpha finished'}
            status, view = self.request('POST', '/v1/sessions/%s/steer' % steer_sid, steer_body)
            self.assertEqual((status, view['state'], view['duplicate'], view['fallback']),
                             (200, 'accepted', False, None), view)
            status, view = self.request('POST', '/v1/sessions/%s/steer' % steer_sid, steer_body)
            self.assertEqual((view['state'], view['duplicate']), ('accepted', True), view)
            self.assertEqual(len(log_entries(self.steer_log, 'eventId', 'task-outcome:' + alpha_id)), 1)

            # Cancel beta: confirmed locally, and releasing its gate cannot
            # restart it. Steering for its event stays suppressed. (Beta has
            # no lead session, so resume-once suppression for a cancelled
            # in-session task is covered by test_resume_once_happy_race_and_fallbacks.)
            cancelled = tool(10, 'cancel_task', {'taskId': beta_id})['structuredContent']
            self.assertEqual(cancelled['status'], 'cancelled')
            fixture_wait(lambda: self.request('GET', '/v1/tasks/' + beta_id)[1].get('cancellationConfirmed') is True,
                         'beta cancellation confirmed')
            release('beta')
            beta_now = self.request('GET', '/v1/tasks/' + beta_id)[1]
            self.assertEqual(beta_now['status'], 'cancelled')
            self.assertNotIn('done-beta', beta_now.get('output') or '')
            with sqlite3.connect(Path(self.tmp.name) / 'executions.sqlite3') as db:
                self.assertEqual(db.execute('SELECT count(*) FROM task_outcomes WHERE taskId=?',
                                            (beta_id,)).fetchone()[0], 1)
            status, view = self.request('POST', '/v1/sessions/%s/steer' % steer_sid,
                                        {'agentId': 'probe-steer', 'eventId': 'task-outcome:' + beta_id,
                                         'message': 'beta cancelled'})
            self.assertEqual((view['state'], view['reason'], view['fallback']),
                             ('suppressed', 'cancelled', 'inbox'), view)
            self.assertEqual(log_entries(self.steer_log, 'eventId', 'task-outcome:' + beta_id), [])
            self.assertEqual(polls(), [])  # cancel and read-by-uri are not polls
        finally:
            try:
                proc.stdin.close()
            except Exception:
                pass
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
            proc.stdout.close()
            proc.stderr.close()

        # Gamma completes before the disconnect/restart, urgent and unacked.
        gamma = self.submit('e2e-gated', 'gamma SECRET_PROMPT_GAMMA', urgency='urgent', requestId='e2e-gamma')
        fixture_wait(lambda: started('gamma'), 'gamma started')
        release('gamma')
        self.assertEqual(self.wait(gamma)['status'], 'completed')  # fixture sync

        # Tools-only fallback, before disconnect: a separate MCP process that
        # never subscribes reads gamma exactly once, with no wait/list polls.
        # (Task reads are in-memory; after the restart below, the durable
        # replay path is pending/SSE instead.)
        fallback_requests = [
            {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/list'},
            {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call',
             'params': {'name': 'get_task', 'arguments': {'taskId': gamma['id']}}}]
        result = subprocess.run([str(BIN), 'mcp'],
                                input=''.join(json.dumps(r) + '\n' for r in fallback_requests),
                                text=True, capture_output=True, env=mcp_env, timeout=10, check=True)
        replies = {r['id']: r for r in map(json.loads, result.stdout.splitlines())}
        self.assertEqual(replies[2]['result']['structuredContent']['status'], 'completed')
        self.assertIn('done-gamma', replies[2]['result']['structuredContent']['output'])
        fallback_polls = [r for r in fallback_requests if r['method'] == 'tools/call'
                          and r['params']['name'] in ('get_task', 'wait_task', 'list_tasks')]
        self.assertEqual(len(fallback_polls), 1)
        self.assertFalse(any(r['method'] == 'resources/subscribe' for r in fallback_requests))

        self.stop()
        self.start()

        # After restart: beta and gamma replay identically twice, alpha's
        # resume acknowledgement persisted, and nothing leaked. Streaming
        # the same rows still does not acknowledge them.
        expected_pending = ['task-outcome:' + beta_id, 'task-outcome:' + gamma['id']]
        self.assertEqual(pending_ids(), expected_pending)
        self.assertEqual(pending_ids(), expected_pending)
        status, body = self.request('GET', '/v1/outcomes/pending?limit=100')
        self.assertNotIn('SECRET', json.dumps(body))
        self.assertTrue(all(set(row) == {'eventId', 'taskId', 'delegator', 'status', 'finishedAt'}
                            for row in body['outcomes']))
        status, alerts = self.request('GET', '/v1/alerts')
        self.assertEqual([row['taskId'] for row in alerts['urgent']], [gamma['id']], alerts)
        conn, response = self.open_stream()
        frames = [self.read_sse_event(response), self.read_sse_event(response)]
        self.assertEqual([f['data']['eventId'] for f in frames], expected_pending)
        self.assertNotIn('SECRET', json.dumps(frames))
        self.close_stream(conn, response)
        self.assertEqual(pending_ids(), expected_pending)

        for event_id in expected_pending:
            for _ in range(2):  # acknowledgement is idempotent: no duplicate action
                self.assertEqual(self.request('POST', '/v1/outcomes/ack', {'eventId': event_id})[0], 200)
        self.assertEqual(pending_ids(), [])
        status, legacy = self.request('GET', '/v1/outcomes')
        self.assertEqual({row['taskId'] for row in legacy['outcomes']}, {alpha_id, beta_id, gamma['id']})

        # The resume ledger and the answered question survive the restart too.
        status, view = self.request('POST', '/v1/sessions/%s/resume-once' % sid,
                                    {'agentId': 'probe-stdio', 'taskId': alpha_id})
        self.assertEqual((status, view['state']), (200, 'accepted'), view)
        self.assertEqual(len(log_entries(self.resume_log, 'taskId', alpha_id)), 1)
        status, reqs = self.request('GET', '/v1/teams/%s/requests' % team_id)
        self.assertEqual(reqs.get('requests'), [], reqs)
        status, history = self.request('GET', '/v1/history/conversations?teamId=' + team_id + '&limit=200')
        answer = next(m for m in history['messages'] if m['body'] == 'Use v2')
        self.assertEqual(answer['replyTo'], question['id'])

    def test_http_adapter(self):
        task = self.submit('http', 'http input')
        result = self.wait(task)
        self.assertEqual(result['status'], 'completed', result)
        self.assertEqual(result['output'], 'http success')
        body, headers = self.received[0]
        self.assertEqual(body['protocolVersion'], 'relay.adapter/v1')
        self.assertEqual(body['task']['input'], 'http input')
        self.assertEqual(body['task']['id'], task['id'])
        self.assertNotIn('Authorization', headers)

    def test_auth_and_public_status(self):
        self.assertEqual(self.request('GET', '/v1/status', token=None)[0], 401)
        self.assertEqual(self.request('GET', '/v1/status', token='wrong')[0], 401)
        task = self.submit(text='private prompt')
        self.assertNotIn('input', task)
        self.assertNotIn('private prompt', json.dumps(self.request('GET', '/v1/tasks')[1]))
        self.assertNotIn('input', self.wait(task))

    def test_owner_routes_require_owner_before_method_validation(self):
        for path in ('/v1/inbox/peek', '/v1/history/conversations',
                     '/v1/delegation/proposals', '/v1/history/tasks',
                     '/v1/sessions', '/v1/workflows', '/v1/teams'):
            with self.subTest(path=path):
                self.assertEqual(self.request('DELETE', path, token=None)[0], 401)
                self.assertEqual(self.request('DELETE', path, token='wrong')[0], 403)
        for path in ('/v1/inbox/peek', '/v1/history/conversations',
                     '/v1/delegation/proposals', '/v1/history/tasks'):
            with self.subTest(owner_path=path):
                self.assertEqual(self.request('DELETE', path)[0], 405)

    def test_echo_and_idempotency(self):
        task = self.submit(text='hello relay', requestId='stable-id')
        self.assertEqual(self.submit(text='hello relay', requestId='stable-id')['id'], task['id'])
        result = self.wait(task)
        self.assertEqual(result['status'], 'completed')
        self.assertEqual(result['output'], 'hello relay')

    def test_fifo_and_cancel_running(self):
        first = self.submit('slow', 'first')
        self.wait(first, ('running',))
        second = self.submit('slow', 'second')
        third = self.submit('echo', 'third')
        self.assertEqual(self.request('GET', '/v1/tasks/' + second['id'])[1]['status'], 'queued')
        self.assertEqual(self.request('GET', '/v1/tasks/' + third['id'])[1]['status'], 'queued')
        self.assertEqual(self.request('DELETE', '/v1/tasks/' + first['id'])[1]['status'], 'cancelled')
        self.wait(second, ('running',))
        self.assertEqual(self.request('GET', '/v1/tasks/' + third['id'])[1]['status'], 'queued')
        self.assertEqual(self.wait(second)['status'], 'completed')
        self.assertEqual(self.wait(third)['status'], 'completed')

    def test_timeout(self):
        task = self.submit('slow', 'timeout', timeoutMs=100)
        self.assertEqual(self.wait(task)['status'], 'timed_out')

    @unittest.skipUnless(sys.platform.startswith('linux'), 'systemd fixture')
    def test_inspect_native_service_definition_without_manager_calls(self):
        root = Path(self.tmp.name) / 'native identity'
        home, package, fake = root / 'home', root / 'package %', root / 'fake'
        for directory in (home, package, fake):
            directory.mkdir(parents=True, mode=0o700)
        binary = package / 'agent-relay'
        shutil.copy2(BIN, binary)
        installer = package / 'install-native-service.sh'
        shutil.copy2(ROOT / 'scripts/install-native-service.sh', installer)
        token, agents = home / 'private token', home / 'agents.json'
        token.write_text('synthetic-secret')
        token.chmod(0o600)
        agents.write_text('{"agents": []}')
        log = root / 'manager.log'
        manager = fake / 'systemctl'
        manager.write_text('#!/bin/sh\nprintf "%s\\n" "$*" >> "$FAKE_MANAGER_LOG"\n'
                           'case "$*" in *" show "*) echo not-found;; esac\nexit 0\n')
        manager.chmod(0o755)
        # This manager starts nothing. The port answers once the definition is written.
        curl = fake / 'curl'
        curl.write_text('#!/bin/sh\n[ -e "$HOME/.config/systemd/user/agent-relay-native.service" ] || exit 7\n')
        curl.chmod(0o755)
        env = dict(self.env, HOME=str(home), PATH=str(fake) + os.pathsep + os.environ['PATH'],
                   FAKE_MANAGER_LOG=str(log))
        for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
            env.pop(key, None)
        installed = subprocess.run([str(installer), 'install', '--token-file', str(token),
                                    '--agents-file', str(agents), '--port', '43512'],
                                   env=env, capture_output=True, text=True, timeout=10)
        self.assertEqual(installed.returncode, 0, installed.stderr)
        calls = log.read_text()
        def inspect(exe=binary, context=env):
            return subprocess.run([str(exe), 'release', 'inspect-native-service'], env=context,
                                  capture_output=True, text=True, timeout=10)
        result = inspect()
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads(result.stdout)
        self.assertEqual((receipt['kind'], receipt['label'], receipt['port']),
                         ('systemd', 'agent-relay-native.service', 43512))
        self.assertNotIn('synthetic-secret', result.stdout + result.stderr)
        self.assertNotIn(str(token), result.stdout + result.stderr)
        self.assertEqual(log.read_text(), calls)
        foreign = package / 'another-binary'
        shutil.copy2(binary, foreign)
        self.assertNotEqual(inspect(foreign).returncode, 0)
        self.assertNotEqual(inspect(context=dict(env, AGENT_RELAY_WORKER_TOKEN='worker')).returncode, 0)
        unit = Path(receipt['path'])
        unit.write_text(unit.read_text() + 'ExecStartPre=/bin/false\n')
        self.assertNotEqual(inspect().returncode, 0)
        self.assertEqual(log.read_text(), calls)

    def test_release_check_running_against_native_service(self):
        code, health = self.request('GET', '/healthz', token=None)
        self.assertEqual(code, 200)
        commit = health['revision']['commit']
        env = dict(self.env, AGENT_RELAY_URL=f'http://127.0.0.1:{self.port}',
                   AGENT_RELAY_TOKEN='unrelated-credential')
        env.pop('A2A_RELAY_TOKEN', None)
        run = subprocess.run([str(BIN), 'release', 'check-running'], env=env,
                             capture_output=True, text=True, timeout=8)
        if commit is None:
            self.assertNotEqual(run.returncode, 0)
            self.assertIn('unverified', run.stderr)
        else:
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertEqual(json.loads(run.stdout), {'ready': True, 'commit': commit})
            non_loopback = subprocess.run([str(BIN), 'release', 'check-running'],
                                          env=dict(env, AGENT_RELAY_URL='http://192.0.2.1:43124'),
                                          capture_output=True, text=True, timeout=8)
            self.assertNotEqual(non_loopback.returncode, 0)
            self.assertIn('loopback', non_loopback.stderr)
            any_address = dict(env, AGENT_RELAY_HOST='0.0.0.0')
            any_address.pop('AGENT_RELAY_URL', None)
            any_address.pop('A2A_RELAY_URL', None)
            refused = subprocess.run([str(BIN), 'release', 'check-running'], env=any_address,
                                     capture_output=True, text=True, timeout=8)
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn('loopback', refused.stderr)
        worker = subprocess.run([str(BIN), 'release', 'check-running'],
                                env=dict(env, AGENT_RELAY_WORKER_TOKEN='worker'),
                                capture_output=True, text=True, timeout=8)
        self.assertNotEqual(worker.returncode, 0)
        self.assertIn('owner', worker.stderr)

    def test_python_rust_python_ledger_roundtrip(self):
        # Python creates the original ledger before the native process opens it.
        self.stop()
        state = Path(self.tmp.name) / 'roundtrip-state'
        state.mkdir(mode=0o700)
        ledger_path = state / 'executions.sqlite3'
        ledger = ExecutionHistory(ledger_path)
        try:
            ledger.record({'id': 'python-root', 'rootTaskId': 'python-root', 'depth': 0,
                           'sessionId': 'session-fixture', 'agentId': 'echo',
                           'workflowId': 'workflow-fixture', 'stepId': 'step-fixture',
                           'teamId': 'team-fixture', 'assignmentId': 'assignment-fixture',
                           'participantId': 'participant-fixture', 'status': 'completed',
                           'createdAt': '2024-01-01T00:00:00.000Z',
                           'startedAt': '2024-01-01T00:00:01.000Z',
                           'finishedAt': '2024-01-01T00:00:03.000Z',
                           'input': 'sensitive fixture input', 'output': 'sensitive fixture output',
                           '_usage': {'inputTokens': 17, 'outputTokens': 9}})
            ledger.record({'id': 'python-child', 'parentTaskId': 'python-root',
                           'rootTaskId': 'python-root', 'depth': 1, 'agentId': 'echo',
                           'sessionId': 'session-fixture', 'workflowId': 'workflow-fixture',
                           'stepId': 'child-step', 'status': 'running',
                           'createdAt': '2024-01-01T00:00:04.000Z',
                           'startedAt': '2024-01-01T00:00:05.000Z',
                           'inputChars': 12, '_usage': {'inputTokens': 5}})
        finally:
            ledger.close()
        self.env['AGENT_RELAY_STATE_DIR'] = str(state)
        self.env['XDG_STATE_HOME'] = str(state)
        self.start()
        code, native_history = self.request('GET', '/v1/history/tasks')
        self.assertEqual(code, 200)
        rows = {row['id']: row for row in native_history['tasks']}
        self.assertEqual(set(rows), {'python-root', 'python-child'})
        root, child = rows['python-root'], rows['python-child']
        self.assertEqual(root['status'], 'completed')
        self.assertEqual((root['inputTokens'], root['outputTokens'], root['runtimeMs']), (17, 9, 2000))
        self.assertEqual((root['teamId'], root['assignmentId'], root['participantId']),
                         ('team-fixture', 'assignment-fixture', 'participant-fixture'))
        self.assertEqual((child['parentTaskId'], child['rootTaskId'], child['depth']),
                         ('python-root', 'python-root', 1))
        self.assertEqual((child['sessionId'], child['workflowId'], child['stepId']),
                         ('session-fixture', 'workflow-fixture', 'child-step'))
        self.assertEqual(child['status'], 'interrupted')
        self.assertIsNotNone(child['finishedAt'])
        self.assertIsNone(child['runtimeMs'])
        self.assertEqual(child['inputTokens'], 5)
        self.assertNotIn('sensitive fixture', json.dumps(native_history))
        code, usage = self.request('GET', '/v1/history/usage?workflowId=workflow-fixture')
        self.assertEqual(code, 200)
        self.assertEqual((usage['totals']['taskCount'], usage['totals']['inputTokens'],
                          usage['totals']['outputTokens']), (2, 22, 9))
        self.assertEqual(usage['totals']['outputTokensMissing'], 1)
        created = self.submit(text='new native fixture', requestId='roundtrip-native')
        self.assertEqual(self.wait(created)['status'], 'completed')
        self.stop()
        ledger = ExecutionHistory(ledger_path)
        try:
            rows = {row['id']: row for row in ledger.tasks({})['tasks']}
            self.assertEqual(set(rows), {'python-root', 'python-child', created['id']})
            self.assertEqual(rows['python-root'], root)
            self.assertEqual(rows['python-child'], child)
            native = rows[created['id']]
            self.assertEqual(native['status'], 'completed')
            self.assertEqual(native['agentId'], 'echo')
            self.assertEqual(native['rootTaskId'], created['id'])
            self.assertEqual(native['inputChars'], len('new native fixture'))
            self.assertNotIn('new native fixture', json.dumps(rows))
            totals = ledger.usage({})['totals']
            self.assertEqual((totals['taskCount'], totals['inputTokens'], totals['outputTokens']),
                             (3, 22, 9))
        finally:
            ledger.close()

    def test_history_pages_match_python_for_missing_empty_and_equal_timestamps(self):
        from urllib.parse import urlencode
        self.stop()
        state = Path(self.tmp.name) / 'mixed-timestamps-state'
        state.mkdir(mode=0o700)
        early, late = '2026-01-01T00:00:01Z', '2026-01-01T00:00:02Z'
        created = {'a': None, 'b': '', 'c': early, 'd': None, 'e': '', 'f': late,
                   'g': early, 'h': None, 'i': '', 'j': late, 'k': early}
        ledger = ExecutionHistory(state / 'executions.sqlite3')
        try:
            for ident, value in created.items():
                ledger.record({'id': ident, 'agentId': 'even' if ident in 'bdfhj' else 'odd',
                               'status': 'completed', 'createdAt': value})
        finally:
            ledger.close()
        reference = [(ident, created[ident]) for ident in 'jfkgcihedba']

        def native(filters):
            status, page = self.request('GET', '/v1/history/tasks?' + urlencode(filters))
            self.assertEqual(status, 200, page)
            return page

        def check(runtime, read):
            """Page through every filter, then continue from every cursor an earlier release issued."""
            cursors = []
            for filters, idents in (({}, 'abcdefghijk'), ({'agentId': 'even'}, 'bdfhj'), ({'agentId': 'odd'}, 'acegik')):
                expected = [row for row in reference if row[0] in idents]
                for limit in ('1', '2', '500'):
                    with self.subTest(runtime=runtime, filters=filters, limit=limit):
                        seen, cursor = [], None
                        while True:
                            page = read({**filters, 'limit': limit, **({'cursor': cursor} if cursor else {})})
                            seen.extend((row['id'], row['createdAt']) for row in page['tasks'])
                            self.assertLessEqual(len(seen), len(expected))
                            cursor = page['nextCursor']
                            cursors.append(cursor)
                            if cursor is None:
                                break
                        self.assertEqual(seen, expected)
            for position, (ident, value) in enumerate(reference, 1):
                with self.subTest(runtime=runtime, after=ident):
                    cursor = base64.urlsafe_b64encode(
                        json.dumps([value or '', ident], separators=(',', ':')).encode()).decode()
                    self.assertEqual([(row['id'], row['createdAt']) for row in read({'cursor': cursor})['tasks']],
                                     reference[position:])
            return cursors

        self.env['AGENT_RELAY_STATE_DIR'] = str(state)
        self.env['XDG_STATE_HOME'] = str(state)
        self.start()
        native_cursors = check('native', native)
        self.stop()
        ledger = ExecutionHistory(state / 'executions.sqlite3')
        try:
            self.assertEqual(check('python', ledger.tasks), native_cursors)
        finally:
            ledger.close()

    def test_restart_history(self):
        task = self.submit(text='persisted', requestId='persisted-id')
        self.assertEqual(self.wait(task)['status'], 'completed')
        self.stop()
        self.start()
        status, history = self.request('GET', '/v1/history/tasks')
        self.assertEqual(status, 200)
        self.assertIn(task['id'], json.dumps(history))

    def test_stdio_worker_delegation_and_revocation(self):
        root = self.submit('lead', 'stdio input')
        result = self.wait(root)
        self.assertEqual(result['status'], 'completed', result)
        self.assertEqual(result['output'], 'stdio input')
        info = json.loads(self.worker_result.read_text())
        self.assertEqual(info['parent'], root['id'])
        child = info['child']
        self.assertEqual(child['parentTaskId'], root['id'])
        self.assertEqual(child['rootTaskId'], root['id'])
        self.assertEqual(self.wait(child)['status'], 'completed')
        status, _ = self.request('POST', '/v1/tasks',
                                 {'agentId': 'echo', 'input': 'late'}, token=info['token'])
        self.assertIn(status, (401, 403))

    def test_restart_interrupts_running_and_queued(self):
        running = self.submit('slow', 'running')
        self.wait(running, ('running',))
        queued = self.submit('slow', 'queued')
        self.assertEqual(self.request('GET', '/v1/tasks/' + queued['id'])[1]['status'], 'queued')
        self.stop()
        self.start()
        status, history = self.request('GET', '/v1/history/tasks')
        self.assertEqual(status, 200)
        rows = history['tasks']
        by_id = {row['id']: row for row in rows}
        self.assertEqual(by_id[running['id']]['status'], 'interrupted')
        self.assertEqual(by_id[queued['id']]['status'], 'interrupted')

    def test_restart_reports_interrupted_tasks_oldest_first(self):
        status, subscription = self.request('POST', '/v1/subscriptions', {
            'scopeKind': 'session', 'scopeId': 'restart-order', 'lifetime': 'persistent'})
        self.assertEqual(status, 200, subscription)
        submitted = [self.submit('slow', str(n), sessionId='restart-order')['id'] for n in range(5)]
        self.stop()
        self.start()
        for path in ('/v1/outcomes', '/v1/outcomes/pending'):
            with self.subTest(path=path):
                status, body = self.request('GET', path)
                self.assertEqual(status, 200, body)
                self.assertEqual([(row['taskId'], row['status']) for row in body['outcomes']],
                                 [(task, 'interrupted') for task in submitted])
        with self.subTest(path='/v1/events'):
            status, body = self.request('GET', '/v1/events?subscriptionId=' + subscription['subscriptionId'])
            self.assertEqual(status, 200, body)
            self.assertEqual([event['taskId'] for event in body['events'] if event['kind'] == 'task.interrupted'],
                             submitted)

    def test_persisted_delegated_task_outcomes(self):
        release = Path(self.tmp.name) / 'lead-release'
        lead_file = Path(self.tmp.name) / 'lead-outcomes.json'
        lead = Path(self.tmp.name) / 'outcome-lead.py'
        lead.write_text('''import json, os, sys, time, urllib.request
json.load(sys.stdin)
url = os.environ["AGENT_RELAY_URL"]
token = os.environ["AGENT_RELAY_WORKER_TOKEN"]
req = urllib.request.Request(url + "/v1/tasks", data=json.dumps({"agentId": "echo", "input": "worker child secret"}).encode(), headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"})
with urllib.request.urlopen(req) as response:
    child = json.load(response)
open(os.environ["LEAD_FILE"] + ".tmp", "w").write(json.dumps({"token": token, "parent": os.environ["AGENT_RELAY_PARENT_TASK_ID"], "child": child["id"]})); os.replace(os.environ["LEAD_FILE"] + ".tmp", os.environ["LEAD_FILE"])
while not os.path.exists(os.environ["LEAD_RELEASE"]):
    time.sleep(0.02)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": "lead done"}))
''')
        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        agents = json.loads(agents_path.read_text())
        agents['agents'].append({'id': 'outcome-lead', 'type': 'stdio', 'command': sys.executable,
                                 'args': [str(lead)], 'delegateTo': ['echo'],
                                 'env': {'LEAD_FILE': str(lead_file), 'LEAD_RELEASE': str(release)}})
        agents_path.write_text(json.dumps(agents))
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '2'
        self.stop()
        self.start()
        first = self.submit('echo', 'secret owner first')
        self.assertEqual(self.wait(first)['status'], 'completed')
        second = self.submit('echo', 'secret owner second')
        self.assertEqual(self.wait(second)['status'], 'completed')
        failed = self.submit('fail', 'secret owner fail')
        self.assertEqual(self.wait(failed)['status'], 'failed')
        cancelled = self.submit('slow', 'cancel me')
        self.assertEqual(self.request('DELETE', '/v1/tasks/' + cancelled['id'])[1]['status'], 'cancelled')
        timed = self.submit('slow', 'timeout', timeoutMs=100)
        self.assertEqual(self.wait(timed)['status'], 'timed_out')
        status, root = self.request('POST', '/v1/tasks', {'agentId': 'outcome-lead', 'input': 'lead secret'})
        self.assertEqual(status, 202, root)
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline and not lead_file.exists():
            time.sleep(.02)
        if not lead_file.exists():
            self.fail('lead did not delegate: ' + json.dumps(self.request('GET', '/v1/tasks/' + root['id'])[1]))
        info = json.loads(lead_file.read_text())
        self.assertEqual(info['parent'], root['id'])
        self.assertEqual(self.wait({'id': info['child']})['status'], 'completed')
        self.assertEqual(self.request('GET', '/v1/outcomes', token=None)[0], 401)
        self.assertEqual(self.request('POST', '/v1/outcomes', {})[0], 405)
        self.assertEqual(self.request('GET', '/v1/outcomes?limit=1')[0], 400)
        def outcomes(token=TOKEN):
            status, body = self.request('GET', '/v1/outcomes', token=token)
            self.assertEqual(status, 200, body)
            return body['outcomes']
        worker_events = outcomes(info['token'])
        self.assertEqual([(e['taskId'], e['delegator'], e['status']) for e in worker_events],
                         [(info['child'], root['id'], 'completed')])
        owner_events = outcomes()
        # Completion order of concurrently running tasks is not submission order.
        self.assertEqual({(e['taskId'], e['delegator'], e['status']) for e in owner_events},
                         {(first['id'], 'owner', 'completed'), (second['id'], 'owner', 'completed'),
                          (failed['id'], 'owner', 'failed'), (cancelled['id'], 'owner', 'cancelled'),
                          (timed['id'], 'owner', 'timed_out')})
        self.assertTrue(all(e['eventId'].startswith('task-outcome:') for e in owner_events + worker_events))
        self.assertTrue(all(e['eventId'] == 'task-outcome:' + e['taskId'] for e in owner_events + worker_events))
        self.assertNotIn('secret', json.dumps(owner_events + worker_events))
        release.write_text('go')
        self.assertEqual(self.wait(root)['status'], 'completed')
        self.assertEqual(self.request('GET', '/v1/outcomes', token=info['token'])[0], 401)
        before = outcomes()
        self.assertEqual({e['taskId'] for e in before}, {first['id'], second['id'], failed['id'],
                                                        cancelled['id'], timed['id'], root['id']})
        self.stop()
        self.start()
        self.assertEqual(outcomes(), before)
        self.assertEqual(self.request('GET', '/v1/outcomes', token=info['token'])[0], 401)

    def test_outcome_pending_replay_ack_cursor_and_recipient_isolation(self):
        from urllib.parse import quote
        release = Path(self.tmp.name) / 'replay-lead-release'
        lead_file = Path(self.tmp.name) / 'replay-lead.json'
        lead = Path(self.tmp.name) / 'replay-lead.py'
        lead.write_text('''import json, os, sys, time, urllib.request
json.load(sys.stdin)
url = os.environ["AGENT_RELAY_URL"]
token = os.environ["AGENT_RELAY_WORKER_TOKEN"]
req = urllib.request.Request(url + "/v1/tasks", data=json.dumps({"agentId": "echo", "input": "child secret"}).encode(), headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"})
with urllib.request.urlopen(req) as response:
    child = json.load(response)
open(os.environ["LEAD_FILE"] + ".tmp", "w").write(json.dumps({"token": token, "parent": os.environ["AGENT_RELAY_PARENT_TASK_ID"], "child": child["id"]})); os.replace(os.environ["LEAD_FILE"] + ".tmp", os.environ["LEAD_FILE"])
while not os.path.exists(os.environ["LEAD_RELEASE"]):
    time.sleep(0.02)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": "lead done"}))
''')
        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        agents = json.loads(agents_path.read_text())
        agents['agents'].append({'id': 'replay-lead', 'type': 'stdio', 'command': sys.executable,
                                 'args': [str(lead)], 'delegateTo': ['echo'],
                                 'env': {'LEAD_FILE': str(lead_file), 'LEAD_RELEASE': str(release)}})
        agents_path.write_text(json.dumps(agents))
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '2'
        self.stop()
        self.start()
        first = self.submit('echo', 'secret A')
        self.assertEqual(self.wait(first)['status'], 'completed')
        second = self.submit('echo', 'secret B')
        self.assertEqual(self.wait(second)['status'], 'completed')
        event_a = 'task-outcome:' + first['id']
        event_b = 'task-outcome:' + second['id']

        def pending(query='', token=TOKEN):
            return self.request('GET', '/v1/outcomes/pending' + query, token=token)

        def pending_events(query='', token=TOKEN):
            status, body = pending(query, token)
            self.assertEqual(status, 200, body)
            self.assertNotIn('secret', json.dumps(body))
            return body

        self.assertEqual(pending(token=None)[0], 401)
        self.assertEqual(self.request('POST', '/v1/outcomes/pending', {})[0], 405)
        self.assertEqual(self.request('GET', '/v1/outcomes/ack')[0], 405)
        for bad in ('?limit=0', '?limit=101', '?limit=abc', '?foo=1', '?cursor='):
            self.assertEqual(pending(bad)[0], 400, bad)
        page = pending_events('?limit=1')
        self.assertEqual([e['eventId'] for e in page['outcomes']], [event_a])
        self.assertEqual(set(page['outcomes'][0]),
                         {'eventId', 'taskId', 'delegator', 'status', 'finishedAt'})
        cursor = page['nextCursor']
        self.assertIsInstance(cursor, str)
        self.assertTrue(cursor)
        # Disconnect after reading A without acknowledging: a fresh poll replays A.
        replay = pending_events('?limit=1')
        self.assertEqual(replay['outcomes'], page['outcomes'])
        # The replayed cursor is re-encoded with a fresh exp, so its string
        # may differ across a second boundary; its payload must not.
        replay_payload = outcome_cursor_payload(replay['nextCursor'])
        cursor_payload = outcome_cursor_payload(cursor)
        self.assertEqual(replay_payload['v'], 1)
        self.assertEqual(replay_payload['d'], cursor_payload['d'])
        self.assertEqual(replay_payload['s'], cursor_payload['s'])
        self.assertGreater(replay_payload['exp'], int(time.time()))
        # The cursor pages forward to B; a tampered cursor is rejected with no data.
        # Use the replayed cursor here to prove the server accepts it.
        page2 = pending_events('?limit=1&cursor=' + quote(replay['nextCursor'], safe=''))
        self.assertEqual([e['eventId'] for e in page2['outcomes']], [event_b])
        self.assertIsNone(page2['nextCursor'])
        tampered = cursor[:-1] + ('0' if cursor[-1] != '0' else '1')
        status, body = pending('?cursor=' + quote(tampered, safe=''))
        self.assertEqual((status, body), (400, {'error': 'invalid_cursor'}))
        # Acknowledgement is idempotent, and the legacy read still lists every outcome.
        for _ in range(2):
            status, acked = self.request('POST', '/v1/outcomes/ack', {'eventId': event_a})
            self.assertEqual((status, acked),
                             (200, {'ok': True, 'eventId': event_a, 'acknowledged': True}))
        self.assertEqual([e['eventId'] for e in pending_events()['outcomes']], [event_b])
        status, legacy = self.request('GET', '/v1/outcomes')
        self.assertEqual([e['eventId'] for e in legacy['outcomes']], [event_a, event_b])
        self.assertEqual(self.request('POST', '/v1/outcomes/ack', {'eventId': 'task-outcome:missing'})[0], 404)
        self.assertEqual(self.request('POST', '/v1/outcomes/ack', {})[0], 400)
        self.assertEqual(self.request('POST', '/v1/outcomes/ack',
                                      {'eventId': event_b, 'extra': 1})[0], 400)
        # A worker recipient sees only its own child, cannot reuse the owner's
        # cursor or acknowledge the owner's event, and loses access when revoked.
        status, root = self.request('POST', '/v1/tasks', {'agentId': 'replay-lead', 'input': 'lead secret'})
        self.assertEqual(status, 202, root)
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline and not lead_file.exists():
            time.sleep(.02)
        if not lead_file.exists():
            self.fail('lead did not delegate: ' + json.dumps(self.request('GET', '/v1/tasks/' + root['id'])[1]))
        info = json.loads(lead_file.read_text())
        self.assertEqual(info['parent'], root['id'])
        self.assertEqual(self.wait({'id': info['child']})['status'], 'completed')
        child_event = 'task-outcome:' + info['child']
        worker_page = pending_events(token=info['token'])
        self.assertEqual([e['eventId'] for e in worker_page['outcomes']], [child_event])
        self.assertEqual(worker_page['outcomes'][0]['delegator'], root['id'])
        status, body = pending('?cursor=' + quote(cursor, safe=''), token=info['token'])
        self.assertEqual((status, body), (400, {'error': 'invalid_cursor'}))
        self.assertEqual(self.request('POST', '/v1/outcomes/ack', {'eventId': event_a},
                                      token=info['token'])[0], 404)
        self.assertEqual([e['eventId'] for e in pending_events()['outcomes']], [event_b])
        for _ in range(2):
            self.assertEqual(self.request('POST', '/v1/outcomes/ack', {'eventId': child_event},
                                          token=info['token'])[0], 200)
        self.assertEqual(pending_events(token=info['token'])['outcomes'], [])
        release.write_text('go')
        self.assertEqual(self.wait(root)['status'], 'completed')
        self.assertEqual(pending(token=info['token'])[0], 401)
        self.assertEqual(self.request('POST', '/v1/outcomes/ack', {'eventId': child_event},
                                      token=info['token'])[0], 401)
        self.stop()
        self.start()
        self.assertEqual([e['eventId'] for e in pending_events()['outcomes']],
                         [event_b, 'task-outcome:' + root['id']])
        self.assertEqual(self.request('POST', '/v1/outcomes/ack', {'eventId': event_a})[0], 200)
        status, legacy = self.request('GET', '/v1/outcomes')
        self.assertEqual([e['eventId'] for e in legacy['outcomes']],
                         [event_a, event_b, 'task-outcome:' + root['id']])
        after = pending_events('?limit=1&cursor=' + quote(cursor, safe=''))
        self.assertEqual([e['eventId'] for e in after['outcomes']], [event_b])
    def test_notification_preferences_filter_outcome_alerts(self):
        def outcomes():
            status, body = self.request('GET', '/v1/outcomes')
            self.assertEqual(status, 200, body)
            return body['outcomes']

        def task_ids():
            return [row['id'] for row in self.request('GET', '/v1/tasks?limit=1000')[1]['tasks']]

        # An invalid mode is rejected before any task exists.
        before = task_ids()
        status, body = self.request('POST', '/v1/tasks',
                                     {'agentId': 'echo', 'input': 'x', 'notify': 'sometimes'})
        self.assertEqual(status, 400, body)
        self.assertEqual(body['error'], 'invalid_notify')
        self.assertEqual(task_ids(), before)

        silent_ok = self.submit('echo', 'silent success', notify='silent')
        self.assertEqual(silent_ok['notify'], 'silent')
        self.assertEqual(self.wait(silent_ok)['status'], 'completed')
        failure_ok = self.submit('echo', 'failure-only success', notify='failure')
        self.assertEqual(failure_ok['notify'], 'failure')
        self.assertEqual(self.wait(failure_ok)['status'], 'completed')
        failure_bad = self.submit('fail', 'failure-only failure', notify='failure')
        self.assertEqual(self.wait(failure_bad)['status'], 'failed')
        default_ok = self.submit('echo', 'default success')
        self.assertEqual(default_ok['notify'], 'all')
        self.assertEqual(self.wait(default_ok)['status'], 'completed')
        attention_cancelled = self.submit('slow', 'cancel me', notify='attention')
        self.assertEqual(self.request('DELETE', '/v1/tasks/' + attention_cancelled['id'])[1]['status'], 'cancelled')
        failure_cancelled = self.submit('slow', 'cancel me too', notify='failure')
        self.assertEqual(self.request('DELETE', '/v1/tasks/' + failure_cancelled['id'])[1]['status'], 'cancelled')

        alerts = outcomes()
        self.assertEqual([(e['taskId'], e['status'], e['notify']) for e in alerts],
                         [(failure_bad['id'], 'failed', 'failure'),
                          (default_ok['id'], 'completed', 'all'),
                          (attention_cancelled['id'], 'cancelled', 'attention')])
        # Suppressed alerts stay retrievable as tasks and in history.
        silent = self.wait(silent_ok)
        self.assertEqual(silent['status'], 'completed')
        self.assertEqual(silent['output'], 'silent success')
        status, history = self.request('GET', '/v1/history/tasks?limit=500')
        self.assertEqual(status, 200)
        self.assertIn(silent_ok['id'], {row['id'] for row in history['tasks']})

        # A stricter owner policy narrows the delegator's wider choice.
        preferences = Path(self.env['AGENT_RELAY_PREFERENCES_FILE'])
        preferences.write_text(json.dumps({'version': 1, 'revision': 1, 'history': [], 'proposals': [],
                                             'policies': {'global': {'changes': {'notificationMode': 'failure'},
                                                                       'expiresAt': None}}}))
        capped_ok = self.submit('echo', 'capped success', notify='all')
        self.assertEqual(capped_ok['notify'], 'failure')
        self.assertEqual(self.wait(capped_ok)['status'], 'completed')
        capped_bad = self.submit('fail', 'capped failure', notify='all')
        self.assertEqual(self.wait(capped_bad)['status'], 'failed')
        self.assertEqual([e['taskId'] for e in outcomes()],
                         [failure_bad['id'], default_ok['id'], attention_cancelled['id'], capped_bad['id']])

        # An invalid owner policy value rejects new submissions without a task.
        preferences.write_text(json.dumps({'version': 1, 'revision': 2, 'history': [], 'proposals': [],
                                             'policies': {'global': {'changes': {'notificationMode': 'sometimes'},
                                                                       'expiresAt': None}}}))
        before = task_ids()
        self.assertEqual(self.request('POST', '/v1/tasks',
                                      {'agentId': 'echo', 'input': 'x', 'notify': 'all'})[0], 400)
        self.assertEqual(task_ids(), before)
    def test_cancel_branch_cancels_descendants_not_sibling(self):
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '6'
        self.stop()
        self.start()
        branch = self.submit('cancel-branch', 'branch work')
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline and not self.branch_file.exists():
            time.sleep(.05)
        self.assertTrue(self.branch_file.exists(), 'branch did not delegate')
        info = json.loads(self.branch_file.read_text())
        self.assertEqual(info['parent'], branch['id'])
        quick = self.wait({'id': info['quick']})
        self.assertEqual(quick['status'], 'completed')
        child_running = self.wait({'id': info['child']}, ('running',))
        self.assertEqual(child_running['status'], 'running')
        remote_running = self.wait({'id': info['remote']}, ('running',))
        self.assertEqual(remote_running['status'], 'running')
        deadline = time.monotonic() + 8
        grandchild_id = None
        while time.monotonic() < deadline and not grandchild_id:
            _, listing = self.request('GET', '/v1/tasks?limit=100')
            grandchild_id = next((t['id'] for t in listing['tasks'] if t.get('parentTaskId') == info['child']), None)
            time.sleep(.05)
        self.assertIsNotNone(grandchild_id, 'child did not delegate grandchild')
        self.assertEqual(self.wait({'id': grandchild_id}, ('running',))['status'], 'running')
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline and not (self.child_token_file.exists() and self.grandchild_token_file.exists()):
            time.sleep(.05)
        self.assertTrue(self.child_token_file.exists() and self.grandchild_token_file.exists())
        sibling = self.submit('slow', 'sibling work')
        self.assertEqual(self.wait(sibling, ('running',))['status'], 'running')

        status, cancelled = self.request('DELETE', '/v1/tasks/' + branch['id'])
        self.assertEqual(status, 200, cancelled)
        self.assertEqual(cancelled['status'], 'cancelled')
        self.assertEqual(cancelled['cancellation'], 'process_signal')
        self.assertEqual(cancelled['cancellationConfirmed'], False)
        for task_id in (info['child'], grandchild_id, info['remote']):
            value = self.request('GET', '/v1/tasks/' + task_id)[1]
            self.assertEqual(value['status'], 'cancelled', value)
            self.assertEqual(value['cancelledBy'], branch['id'], value)
        remote = self.request('GET', '/v1/tasks/' + info['remote'])[1]
        self.assertEqual(remote['cancellation'], 'request_only')
        self.assertEqual(remote['cancellationConfirmed'], False)
        quick_after = self.request('GET', '/v1/tasks/' + info['quick'])[1]
        self.assertEqual(quick_after['status'], 'completed')
        self.assertEqual(quick_after['finishedAt'], quick['finishedAt'])
        self.assertEqual(quick_after['stale'], True)
        self.assertEqual(quick_after['supersededBy'], branch['id'])
        sibling_owner = self.wait(sibling)
        self.assertEqual(sibling_owner['status'], 'completed')
        self.assertFalse(self.request('GET', '/v1/tasks/' + sibling['id'])[1].get('stale'))

        def wait_confirmed(task_id):
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline:
                value = self.request('GET', '/v1/tasks/' + task_id)[1]
                if value.get('cancellationConfirmed') is True:
                    return value
                time.sleep(.05)
            self.fail('local cancellation never confirmed for %s' % task_id)
        self.assertEqual(wait_confirmed(branch['id'])['status'], 'cancelled')
        self.assertEqual(wait_confirmed(info['child'])['status'], 'cancelled')

        for token in (info['token'], self.child_token_file.read_text(), self.grandchild_token_file.read_text()):
            self.assertEqual(self.request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'revoked'}, token=token)[0], 401)
            self.assertEqual(self.request('GET', '/v1/tasks/' + info['child'], token=token)[0], 401)
        self.assertEqual(self.request('GET', '/v1/outcomes', token=info['token'])[0], 401)

        branch_finished = self.request('GET', '/v1/tasks/' + branch['id'])[1]['finishedAt']
        child_finished = self.request('GET', '/v1/tasks/' + info['child'])[1]['finishedAt']
        status, repeated = self.request('DELETE', '/v1/tasks/' + branch['id'])
        self.assertEqual(status, 200, repeated)
        self.assertEqual(repeated['status'], 'cancelled')
        self.assertEqual(repeated['finishedAt'], branch_finished)
        status, repeated_child = self.request('POST', '/v1/tasks/' + info['child'] + '/cancel', {})
        self.assertEqual(status, 200, repeated_child)
        self.assertEqual(repeated_child['finishedAt'], child_finished)
        self.assertEqual(self.request('GET', '/v1/tasks/' + info['quick'])[1]['finishedAt'], quick['finishedAt'])

        deadline = time.monotonic() + 8
        while time.monotonic() < deadline and info['remote'] not in self.remote_finished:
            time.sleep(.05)
        self.assertIn(info['remote'], self.remote_finished, 'remote adapter never finished its late result')
        time.sleep(.3)
        remote_late = self.request('GET', '/v1/tasks/' + info['remote'])[1]
        self.assertEqual(remote_late['status'], 'cancelled')
        self.assertEqual(remote_late['cancellationConfirmed'], False)
        self.assertNotEqual(remote_late.get('output'), 'remote late')

        with sqlite3.connect(Path(self.tmp.name) / 'executions.sqlite3') as db:
            tasks = dict(db.execute('SELECT id,status FROM tasks').fetchall())
            self.assertEqual(tasks[info['quick']], 'completed')
            self.assertEqual(tasks[info['child']], 'cancelled')
            self.assertEqual(tasks[info['remote']], 'cancelled')
            self.assertEqual(tasks[grandchild_id], 'cancelled')
            self.assertEqual(tasks[sibling['id']], 'completed')
            outcomes = {task: (status, stale) for task, status, stale in
                        db.execute('SELECT taskId,status,stale FROM task_outcomes')}
            self.assertEqual(outcomes[info['quick']], ('completed', 1))
            self.assertEqual(outcomes[info['child']], ('cancelled', 0))
            self.assertEqual(outcomes[info['remote']], ('cancelled', 0))
            self.assertEqual(outcomes[grandchild_id], ('cancelled', 0))
            self.assertEqual(outcomes[sibling['id']], ('completed', 0))
            self.assertEqual(outcomes[branch['id']], ('cancelled', 0))
            self.assertEqual(db.execute('SELECT count(*) FROM task_outcomes WHERE taskId=?', (info['child'],)).fetchone()[0], 1)

    def test_alert_batching_routine_held_urgent_immediate(self):
        def alerts(token=TOKEN):
            return self.request('GET', '/v1/alerts', token=token)

        def task_ids():
            return [row['id'] for row in self.request('GET', '/v1/tasks?limit=1000')[1]['tasks']]

        # An invalid urgency is rejected before any task exists.
        before = task_ids()
        status, body = self.request('POST', '/v1/tasks',
                                     {'agentId': 'echo', 'input': 'x', 'urgency': 'whenever'})
        self.assertEqual(status, 400, body)
        self.assertEqual(body['error'], 'invalid_urgency')
        self.assertEqual(task_ids(), before)

        routine = []
        for index in range(3):
            task = self.submit('echo', 'routine %d' % index)
            self.assertEqual(task['urgency'], 'routine')
            self.assertEqual(self.wait(task)['status'], 'completed')
            routine.append(task)
        urgent = self.submit('echo', 'urgent now', urgency='urgent')
        self.assertEqual(urgent['urgency'], 'urgent')
        self.assertEqual(self.wait(urgent)['status'], 'completed')
        silent_urgent = self.submit('echo', 'urgent but silent',
                                    notify='silent', urgency='urgent')
        self.assertEqual(self.wait(silent_urgent)['status'], 'completed')
        mode_filtered = self.submit('echo', 'urgent but failure-only',
                                    notify='failure', urgency='urgent')
        self.assertEqual(self.wait(mode_filtered)['status'], 'completed')

        status, body = alerts()
        self.assertEqual(status, 200, body)
        self.assertEqual([row['taskId'] for row in body['urgent']], [urgent['id']])
        self.assertEqual(body['batches'], [])
        self.assertEqual(body['pendingRoutine'], 3)
        self.assertEqual(body['windowSeconds'], 60)
        # The flat outcome inbox is unchanged: routine and urgent rows are
        # present individually, suppressed rows are not.
        _, outcome_body = self.request('GET', '/v1/outcomes')
        self.assertEqual([row['taskId'] for row in outcome_body['outcomes']],
                         [t['id'] for t in routine] + [urgent['id']])

        # Age the routine outcomes past the batch window without sleeping:
        # move their finishedAt two minutes into the past in the journal the
        # running server reads.
        import datetime
        past = (datetime.datetime.now(datetime.timezone.utc)
                - datetime.timedelta(seconds=120)).strftime('%Y-%m-%dT%H:%M:%S.%fZ')
        with sqlite3.connect(Path(self.tmp.name) / 'executions.sqlite3') as connection:
            connection.execute(
                "UPDATE task_outcomes SET finishedAt=? WHERE taskId IN (%s)"
                % ','.join('?' * len(routine)),
                [past] + [t['id'] for t in routine])
            connection.commit()
        status, body = alerts()
        self.assertEqual(status, 200, body)
        self.assertEqual([row['taskId'] for row in body['urgent']], [urgent['id']])
        self.assertEqual(body['pendingRoutine'], 0)
        self.assertEqual(len(body['batches']), 1)
        batch = body['batches'][0]
        self.assertEqual(batch['kind'], 'summary')
        self.assertEqual(batch['count'], 3)
        self.assertEqual([row['taskId'] for row in batch['items']],
                         [t['id'] for t in routine])
        self.assertNotIn(urgent['id'], [row['taskId'] for row in batch['items']])

        # Recipient access is rechecked on every read.
        self.assertEqual(alerts(token=None)[0], 401)
        self.assertEqual(alerts(token='wrong')[0], 401)
        self.assertEqual(self.request('POST', '/v1/alerts', {})[0], 405)
        self.assertEqual(self.request('GET', '/v1/alerts?limit=1')[0], 400)

    def test_outcome_stream_reconnect_replays_unacked_without_gap(self):
        self.env.update(AGENT_RELAY_STREAM_HEARTBEAT_MS='200', AGENT_RELAY_STREAM_POLL_MS='50')
        self.stop()
        self.start()
        first = self.submit('echo', 'secret A')
        self.assertEqual(self.wait(first)['status'], 'completed')
        event_a = 'task-outcome:' + first['id']
        self.assertEqual(self.stream_error(token=None), (401, {'error': 'unauthorized'}))
        self.assertEqual(self.stream_error(token='wrong'), (401, {'error': 'unauthorized'}))
        self.assertEqual(self.stream_error(method='POST'), (405, {'error': 'method_not_allowed'}))
        self.assertEqual(self.stream_error(path='/v1/outcomes/stream?token=x')[0], 400)
        self.assertEqual(self.stream_error(last_event_id='not-a-cursor'),
                         (400, {'error': 'invalid_cursor'}))
        conn, response = self.open_stream()
        self.assertEqual(response.status, 200)
        self.assertEqual(response.getheader('Content-Type'), 'text/event-stream')
        frame_a = self.read_sse_event(response)
        self.assertEqual(frame_a['event'], 'outcome')
        self.assertEqual(frame_a['data'], {'eventId': event_a, 'taskId': first['id'],
                                           'delegator': 'owner', 'status': 'completed',
                                           'finishedAt': frame_a['data']['finishedAt']})
        self.assertNotIn('secret', json.dumps(frame_a))
        cursor_a = frame_a['id']
        self.close_stream(conn, response)
        # Streaming never acknowledges: A is still pending after disconnect.
        self.assertEqual([e['eventId'] for e in
                          self.request('GET', '/v1/outcomes/pending')[1]['outcomes']], [event_a])
        second = self.submit('echo', 'secret B')
        self.assertEqual(self.wait(second)['status'], 'completed')
        event_b = 'task-outcome:' + second['id']
        tampered = cursor_a[:-1] + ('0' if cursor_a[-1] != '0' else '1')
        self.assertEqual(self.stream_error(last_event_id=tampered),
                         (400, {'error': 'invalid_cursor'}))
        # Reconnecting with A's id replays unacknowledged A (dedup by eventId), then B.
        conn, response = self.open_stream(last_event_id=cursor_a)
        replay_a = self.read_sse_event(response)
        frame_b = self.read_sse_event(response)
        self.assertEqual([replay_a['data']['eventId'], frame_b['data']['eventId']],
                         [event_a, event_b])
        # The replayed cursor is re-encoded with a fresh exp, so its string
        # may differ across a second boundary; its payload must not.
        replay_payload = outcome_cursor_payload(replay_a['id'])
        cursor_payload = outcome_cursor_payload(cursor_a)
        self.assertEqual(replay_payload['v'], 1)
        self.assertEqual(replay_payload['d'], cursor_payload['d'])
        self.assertEqual(replay_payload['d'], 'owner')
        self.assertEqual(replay_payload['s'], cursor_payload['s'])
        self.assertGreater(replay_payload['exp'], int(time.time()))
        cursor_b = frame_b['id']
        self.assertNotIn('secret', json.dumps(frame_b))
        self.close_stream(conn, response)
        # The server accepts the replayed cursor as Last-Event-ID and
        # replays still-unacknowledged A then B from it.
        conn, response = self.open_stream(last_event_id=replay_a['id'])
        self.assertEqual([self.read_sse_event(response)['data']['eventId'],
                          self.read_sse_event(response)['data']['eventId']],
                         [event_a, event_b])
        self.close_stream(conn, response)
        for _ in range(2):
            self.assertEqual(self.request('POST', '/v1/outcomes/ack', {'eventId': event_a})[0], 200)
        # An acknowledged A is skipped on resume while unacknowledged B replays.
        conn, response = self.open_stream(last_event_id=cursor_b)
        self.assertEqual(self.read_sse_event(response)['data']['eventId'], event_b)
        self.close_stream(conn, response)
        self.assertEqual(self.request('POST', '/v1/outcomes/ack', {'eventId': event_b})[0], 200)
        self.assertEqual(self.request('GET', '/v1/outcomes/pending')[1]['outcomes'], [])

    def test_outcome_stream_caps_slow_reader_and_max_age(self):
        self.env.update(AGENT_RELAY_STREAM_HEARTBEAT_MS='200', AGENT_RELAY_STREAM_POLL_MS='50',
                        AGENT_RELAY_STREAM_MAX_PER_RECIPIENT='2')
        self.stop()
        self.start()
        held = [self.open_stream() for _ in range(2)]
        self.assertTrue(all(response.status == 200 for _, response in held))
        self.assertEqual(self.stream_error(), (429, {'error': 'stream_limit'}))
        # An unread stream does not block other requests or task completion.
        task = self.submit('echo', 'secret slow reader')
        self.assertEqual(self.wait(task)['status'], 'completed')
        frame = self.read_sse_event(held[0][1])
        self.assertEqual(frame['data']['eventId'], 'task-outcome:' + task['id'])
        for conn, response in held:
            self.close_stream(conn, response)
        # The freed slot is reusable once the server notices the disconnects.
        deadline = time.monotonic() + 5
        while True:
            conn, response = self.open_stream()
            if response.status == 200:
                self.close_stream(conn, response)
                break
            self.close_stream(conn, response)
            if time.monotonic() > deadline:
                self.fail('stream slot was not released after disconnect')
            time.sleep(.05)
        self.assertEqual(self.request('POST', '/v1/outcomes/ack',
                                      {'eventId': 'task-outcome:' + task['id']})[0], 200)
        self.env['AGENT_RELAY_STREAM_MAX_AGE_MS'] = '900'
        self.stop()
        self.start()
        conn, response = self.open_stream()
        self.assertEqual(response.status, 200)
        frames = []
        while True:
            frame = self.read_sse_frame(response)
            if frame is None:
                break
            frames.append(frame)
            if len(frames) > 20:
                self.fail('stream did not end at max age')
        self.close_stream(conn, response)
        self.assertTrue(frames)
        self.assertTrue(all(f == {'id': None, 'event': None, 'data': None,
                                   'comment': 'heartbeat'} for f in frames))

    def test_outcome_stream_revocation_stops_worker_without_leaking(self):
        self.env.update(AGENT_RELAY_STREAM_HEARTBEAT_MS='200', AGENT_RELAY_STREAM_POLL_MS='50')
        release1 = Path(self.tmp.name) / 'stream-lead-release1'
        release2 = Path(self.tmp.name) / 'stream-lead-release2'
        lead_file = Path(self.tmp.name) / 'stream-lead.json'
        lead = Path(self.tmp.name) / 'stream-lead.py'
        lead.write_text('''import json, os, sys, time, urllib.request
json.load(sys.stdin)
url = os.environ["AGENT_RELAY_URL"]
headers = {"Authorization": "Bearer " + os.environ["AGENT_RELAY_WORKER_TOKEN"], "Content-Type": "application/json"}
info = {"token": os.environ["AGENT_RELAY_WORKER_TOKEN"], "parent": os.environ["AGENT_RELAY_PARENT_TASK_ID"]}
def delegate(text):
    req = urllib.request.Request(url + "/v1/tasks", data=json.dumps({"agentId": "echo", "input": text}).encode(), headers=headers)
    with urllib.request.urlopen(req) as response:
        return json.load(response)
def record(key):
    info[key] = delegate("child secret " + key)["id"]
    open(os.environ["LEAD_FILE"] + ".tmp", "w").write(json.dumps(info)); os.replace(os.environ["LEAD_FILE"] + ".tmp", os.environ["LEAD_FILE"])
record("child1")
while not os.path.exists(os.environ["LEAD_RELEASE1"]):
    time.sleep(0.02)
record("child2")
while not os.path.exists(os.environ["LEAD_RELEASE2"]):
    time.sleep(0.02)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": "lead done"}))
''')
        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        agents = json.loads(agents_path.read_text())
        agents['agents'].append({'id': 'stream-lead', 'type': 'stdio', 'command': sys.executable,
                                  'args': [str(lead)], 'delegateTo': ['echo'],
                                  'env': {'LEAD_FILE': str(lead_file), 'LEAD_RELEASE1': str(release1),
                                          'LEAD_RELEASE2': str(release2)}})
        agents_path.write_text(json.dumps(agents))
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '2'
        self.stop()
        self.start()
        status, root = self.request('POST', '/v1/tasks', {'agentId': 'stream-lead', 'input': 'lead secret'})
        self.assertEqual(status, 202, root)
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline and not lead_file.exists():
            time.sleep(.02)
        info = json.loads(lead_file.read_text())
        self.assertEqual(self.wait({'id': info['child1']})['status'], 'completed')
        conn, response = self.open_stream(token=info['token'])
        self.assertEqual(response.status, 200)
        first = self.read_sse_event(response)
        self.assertEqual(first['data']['eventId'], 'task-outcome:' + info['child1'])
        self.assertEqual(first['data']['delegator'], root['id'])
        self.assertNotIn('secret', json.dumps(first))
        # The worker's cursor is recipient-bound: the owner cannot reuse it.
        self.assertEqual(self.stream_error(last_event_id=first['id']),
                         (400, {'error': 'invalid_cursor'}))
        release1.write_text('go')
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline and 'child2' not in json.loads(lead_file.read_text()):
            time.sleep(.02)
        info = json.loads(lead_file.read_text())
        self.assertEqual(self.wait({'id': info['child2']})['status'], 'completed')
        second = self.read_sse_event(response)
        self.assertEqual(second['data']['eventId'], 'task-outcome:' + info['child2'])
        release2.write_text('go')
        self.assertEqual(self.wait(root)['status'], 'completed')
        # Revocation ends the stream cleanly; the owner's own lead outcome never arrives.
        self.assertIsNone(self.read_sse_event(response))
        self.assertEqual([first['data']['eventId'], second['data']['eventId']],
                         ['task-outcome:' + info['child1'], 'task-outcome:' + info['child2']])
        self.close_stream(conn, response)
        self.assertEqual(self.stream_error(token=info['token']),
                         (401, {'error': 'unauthorized'}))
    def test_execution_team_state_across_upgrade_restart_and_rollback(self):
        # One shared state dir walks Python -> native (upgrade) -> native
        # (second restart) -> Python (rollback) -> native again. The counting
        # stdio agent appends one log line per actual invocation, so any
        # replay after a restart shows up as an extra line.
        self.stop()
        state = Path(self.tmp.name) / 'shared-state'
        state.mkdir(mode=0o700)
        log = Path(self.tmp.name) / 'adapter-calls.jsonl'
        script = Path(self.tmp.name) / 'counting-agent.py'
        script.write_text('''import json, sys\nreq = json.load(sys.stdin)\ntask = req["task"]\nwith open(sys.argv[1], "a", encoding="utf-8") as fh:\n    fh.write(json.dumps({"taskId": task["id"], "input": task["input"]}) + "\\n")\nprint(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": task["input"], "usage": {"inputTokens": 3, "outputTokens": 4}}))\n''')
        counting = {'id': 'count', 'type': 'stdio', 'command': PYTHON,
                    'args': [str(script), str(log)]}

        def calls():
            return [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []

        python = Relay([counting], env={'AGENT_RELAY_STATE_DIR': str(state)})
        self.addCleanup(python.close)
        status, session = python.request('POST', '/v1/sessions', {'name': ' D2 session '})
        self.assertEqual(status, 201, session)
        session_id, session_created = session['sessionId'], session['createdAt']
        root = python.run_task(agentId='count', input='python-root-input', sessionId=session_id)
        self.assertEqual(root['status'], 'completed', root)
        root_id = root['id']
        status, submitted = python.request('POST', '/v1/workflows', {'name': 'python-wf', 'steps': [
            {'id': 'first', 'agentId': 'count', 'input': 'wf-first'},
            {'id': 'second', 'agentId': 'count', 'needs': ['first'], 'input': '{{first.output}}'}]})
        self.assertEqual(status, 202, submitted)
        py_wf_id = submitted['id']
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            _, py_wf = python.request('GET', '/v1/workflows/' + py_wf_id)
            if py_wf['status'] == 'completed':
                break
            time.sleep(.02)
        self.assertEqual(py_wf['status'], 'completed', py_wf)
        py_outputs = [step['output'] for step in py_wf['steps']]
        self.assertEqual(py_outputs, ['wf-first', 'wf-first'])
        python.close()
        self.assertEqual([call['input'] for call in calls()],
                         ['python-root-input', 'wf-first', 'wf-first'])
        journal_path = state / 'workflows' / (py_wf_id + '.jsonl')
        journal_bytes = journal_path.read_bytes()

        # Team state seeded through the Python store, including a completed
        # attempt carrying a checkpoint and an interrupted Python-owned
        # attempt (no native owner row) that auto-resume must never pick up.
        store = TeamStore(state / 'teams.sqlite3')
        run = store.create_run('D2 cross-restart objective', 'lead',
                               [{'id': 'codex', 'agentId': 'count'},
                                {'id': 'scribe', 'agentId': 'count'}],
                               limits={'auto_resume': True})
        run_id = run['id']
        done_assignment = store.assign(run_id, 'lead', 'codex', 'Completed assignment')
        int_assignment = store.assign(run_id, 'lead', 'scribe', 'Interrupted assignment')
        store.set_phase(run_id, 'lead', 'specification', 'Approved specification', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        done_attempt = store.prepare_attempt(run_id, done_assignment, 'd2-completed-request',
                                             'prompt done', 1, purpose='implementation')['id']
        store.record_attempt_submission(run_id, done_attempt, 'seed-child', 'running')
        store.record_attempt_result(run_id, done_attempt, 'completed',
                                    {'checkpoint': 'a' * 40, 'output': 'done'})
        int_attempt = store.prepare_attempt(run_id, int_assignment, 'd2-interrupted-request',
                                            'prompt interrupted', 1, purpose='implementation')['id']
        store.record_attempt_submission(run_id, int_attempt, 'seed-running', 'running')
        store.mark_interrupted(run_id, int_attempt, 'relay_restarted')
        with sqlite3.connect(state / 'teams.sqlite3') as db:
            # Native DBs carry this table; Python-owned attempts simply have
            # no row in it, which is what keeps auto-resume away from them.
            db.execute('CREATE TABLE IF NOT EXISTS native_attempt_owners (attempt_id TEXT PRIMARY KEY)')

        ledger = ExecutionHistory(state / 'executions.sqlite3')
        try:
            ledger.record({'id': 'seed-child', 'parentTaskId': root_id, 'rootTaskId': root_id,
                           'depth': 1, 'sessionId': session_id, 'agentId': 'count',
                           'teamId': run_id, 'assignmentId': done_assignment,
                           'participantId': 'codex', 'status': 'completed',
                           'createdAt': '2024-01-01T00:00:00.000Z',
                           'startedAt': '2024-01-01T00:00:01.000Z',
                           'finishedAt': '2024-01-01T00:00:03.000Z',
                           'input': 'seed child input', 'output': 'seed child output',
                           '_usage': {'inputTokens': 17, 'outputTokens': 9}})
            ledger.record({'id': 'seed-queued', 'parentTaskId': root_id, 'rootTaskId': root_id,
                           'depth': 1, 'sessionId': session_id, 'agentId': 'count',
                           'status': 'queued', 'createdAt': '2024-01-01T00:00:04.000Z',
                           'inputChars': 9, '_usage': {'inputTokens': 5}})
            ledger.record({'id': 'seed-running', 'parentTaskId': root_id, 'rootTaskId': root_id,
                           'depth': 1, 'sessionId': session_id, 'agentId': 'count',
                           'status': 'running', 'createdAt': '2024-01-01T00:00:05.000Z',
                           'startedAt': '2024-01-01T00:00:06.000Z',
                           'input': 'seed running input', '_usage': {'inputTokens': 6, 'outputTokens': 2}})
        finally:
            ledger.close()

        def check_history(rows):
            root_row = rows[root_id]
            self.assertEqual(root_row['status'], 'completed')
            self.assertEqual((root_row['parentTaskId'], root_row['rootTaskId'], root_row['sessionId']),
                             (None, root_id, session_id))
            self.assertEqual((root_row['inputTokens'], root_row['outputTokens']), (3, 4))
            child = rows['seed-child']
            self.assertEqual(child['status'], 'completed')
            self.assertEqual((child['parentTaskId'], child['rootTaskId'], child['depth']),
                             (root_id, root_id, 1))
            self.assertEqual((child['teamId'], child['assignmentId'], child['participantId']),
                             (run_id, done_assignment, 'codex'))
            self.assertEqual((child['inputTokens'], child['outputTokens'], child['runtimeMs']), (17, 9, 2000))
            for task_id, tokens in (('seed-queued', (5, None)), ('seed-running', (6, 2))):
                row = rows[task_id]
                self.assertEqual(row['status'], 'interrupted', row)
                self.assertEqual((row['parentTaskId'], row['rootTaskId'], row['sessionId']),
                                 (root_id, root_id, session_id))
                self.assertEqual((row['inputTokens'], row['outputTokens']), tokens)
                self.assertIsNone(row['runtimeMs'])
                self.assertIsNotNone(row['finishedAt'])
            wf_rows = [rows[step['taskIds'][0]] for step in py_wf['steps']]
            self.assertEqual([row['status'] for row in wf_rows], ['completed', 'completed'])
            self.assertEqual([(row['workflowId'], row['stepId']) for row in wf_rows],
                             [(py_wf_id, 'first'), (py_wf_id, 'second')])
            self.assertEqual([(row['inputTokens'], row['outputTokens']) for row in wf_rows], [(3, 4), (3, 4)])
            return {task_id: rows[task_id]['finishedAt'] for task_id in ('seed-queued', 'seed-running')}

        def check_team(attempts, assignments):
            by_id = {item['id']: item for item in attempts}
            self.assertEqual(set(by_id), {done_attempt, int_attempt})
            self.assertEqual(by_id[done_attempt]['status'], 'completed')
            self.assertEqual(by_id[done_attempt]['task_id'], 'seed-child')
            self.assertEqual(by_id[done_attempt]['result'], {'checkpoint': 'a' * 40, 'output': 'done'})
            self.assertEqual((by_id[int_attempt]['status'], by_id[int_attempt]['task_id']),
                             ('interrupted', 'seed-running'))
            self.assertEqual({item['id']: item['revision'] for item in assignments},
                             {done_assignment: 1, int_assignment: 1})

        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        registry = json.loads(agents_path.read_text())
        registry['agents'].append(counting)
        agents_path.write_text(json.dumps(registry))
        self.env['AGENT_RELAY_STATE_DIR'] = str(state)
        self.env['XDG_STATE_HOME'] = str(state)

        native_wf = {}

        def check_native(expected_calls):
            _, history = self.request('GET', '/v1/history/tasks')
            rows = {row['id']: row for row in history['tasks']}
            finished = check_history(rows)
            status, imported = self.request('GET', '/v1/workflows/' + py_wf_id)
            self.assertEqual(status, 200, imported)
            self.assertEqual(imported['status'], 'completed')
            self.assertEqual([step['output'] for step in imported['steps']], py_outputs)
            self.assertEqual([(step['status'], step['attempts']) for step in imported['steps']],
                             [('completed', 1), ('completed', 1)])
            self.assertEqual(journal_path.read_bytes(), journal_bytes)
            _, listing = self.request('GET', '/v1/sessions')
            session_row = next(item for item in listing['sessions'] if item['sessionId'] == session_id)
            self.assertEqual((session_row['name'], session_row['createdAt']), ('D2 session', session_created))
            status, team = self.request('GET', '/v1/teams/' + run_id + '/attempts')
            self.assertEqual(status, 200, team)
            _, snapshot = self.request('GET', '/v1/teams/' + run_id)
            check_team(team['attempts'], snapshot['team']['assignments'])
            if native_wf:
                status, current = self.request('GET', '/v1/workflows/' + native_wf['id'])
                self.assertEqual(status, 200, current)
                self.assertEqual(current['status'], 'completed')
                self.assertEqual(current['steps'][0]['output'], native_wf['output'])
                self.assertEqual(current['steps'][0]['taskIds'], native_wf['taskIds'])
            self.assertEqual(len(calls()), expected_calls, calls())
            return finished

        self.start()
        finished_at = check_native(3)

        status, created = self.request('POST', '/v1/workflows', {'steps': [
            {'id': 'native-step', 'agentId': 'count', 'input': 'native-step-input'}]})
        self.assertIn(status, (200, 202), created)
        completed = self.wait_workflow(created['id'])
        self.assertEqual(completed['status'], 'completed', completed)
        native_wf.update(id=created['id'], output=completed['steps'][0]['output'],
                         taskIds=completed['steps'][0]['taskIds'])
        snapshot_path = state / 'workflows-native' / (created['id'] + '.json')
        snapshot_bytes = snapshot_path.read_bytes()
        saved_snapshot = json.loads(snapshot_bytes)
        self.assertEqual(saved_snapshot['steps'][0]['taskIds'], native_wf['taskIds'])
        self.assertEqual(len(calls()), 4, calls())
        _, usage = self.request('GET', '/v1/history/usage')
        totals = usage['totals']
        self.assertEqual((totals['taskCount'], totals['inputTokens'], totals['outputTokens'],
                          totals['outputTokensMissing']), (7, 40, 27, 1), totals)

        self.stop()
        self.start()
        self.assertEqual(check_native(4), finished_at)
        self.assertEqual(snapshot_path.read_bytes(), snapshot_bytes)
        status, resumed = self.request('POST', '/v1/workflows/' + native_wf['id'] + '/resume')
        self.assertIn(status, (200, 202), resumed)
        self.assertEqual(resumed['status'], 'completed')
        self.assertEqual(resumed['steps'][0]['taskIds'], native_wf['taskIds'])
        self.assertEqual(self.request('POST', '/v1/workflows/' + py_wf_id + '/resume')[0], 409)
        self.assertEqual(len(calls()), 4, calls())

        self.stop()
        rollback = Relay([counting], env={'AGENT_RELAY_STATE_DIR': str(state)})
        self.addCleanup(rollback.close)
        status, history = rollback.request('GET', '/v1/history/tasks?limit=100')
        self.assertEqual(status, 200, history)
        rows = {row['id']: row for row in history['tasks']}
        self.assertEqual(check_history(rows), finished_at)
        _, usage = rollback.request('GET', '/v1/history/usage?limit=100')
        self.assertEqual((usage['totals']['taskCount'], usage['totals']['inputTokens'],
                          usage['totals']['outputTokens'], usage['totals']['outputTokensMissing']),
                         (7, 40, 27, 1), usage)
        status, body = rollback.request('GET', '/v1/workflows/' + py_wf_id)
        self.assertEqual((status, body['error']), (404, 'unknown_workflow'), body)
        self.assertEqual(journal_path.read_bytes(), journal_bytes)
        _, listing = rollback.request('GET', '/v1/sessions')
        self.assertIn(session_id, [item['sessionId'] for item in listing['sessions']])
        rolled = TeamStore(state / 'teams.sqlite3')
        check_team(rolled.list_attempts(run_id), rolled.get_run(run_id)['assignments'])
        self.assertEqual(snapshot_path.read_bytes(), snapshot_bytes)
        self.assertEqual(len(calls()), 4, calls())
        rollback.close()

        self.start()
        self.assertEqual(check_native(4), finished_at)
        self.assertEqual(snapshot_path.read_bytes(), snapshot_bytes)

    def test_cross_runtime_delivery(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        with patch.object(artifact_store, 'state_dir', return_value=Path(self.env['AGENT_ARTIFACTS_DIR'])):
            artifact_store.publish('<p>review</p>', slug='review')
            comment = artifact_store.add_comment('review', 'Artifact feedback', to=['codex'])
            run = store.create_run('Review', 'lead', [{'id': 'codex'}])
            store.post_message(run['id'], 'lead', 'codex', 'Team feedback')
            def call(action, body):
                return self.request('POST', '/v1/inbox/' + action, body)
            def receipt(item):
                return {'recipient': 'codex', **{k: item[k] for k in ('surface', 'sourceId', 'id', 'receipt')}}
            status, peek = call('peek', {'recipient': 'codex'})
            self.assertEqual(status, 200)
            self.assertEqual({i['surface'] for i in peek['items']}, {'artifact', 'team'})
            self.assertEqual(peek, delivery.request(store, 'peek', {'recipient': 'codex'}))
            for invalid in ({'recipient': '-abc'}, {'recipient': 'a.'},
                            {'recipient': 'a' * 41}, {'recipient': 'codex', 'limit': 0}):
                with self.assertRaises(ValueError) as error:
                    delivery.request(store, 'peek', invalid)
                status, response = call('peek', invalid)
                self.assertEqual(status, 400)
                self.assertEqual(response['error'], 'invalid_request')
                if 'limit' in invalid:
                    self.assertEqual(response['message'], str(error.exception))
            stale = {'recipient': 'codex', 'surface': 'team', 'sourceId': run['id'],
                     'id': 'missing', 'receipt': 'bad'}
            self.assertEqual(delivery.request(store, 'ack', stale), {'ok': False})
            self.assertEqual(call('ack', stale), (409, {'error': 'stale_receipt'}))
            with sqlite3.connect(Path(self.tmp.name) / 'teams.sqlite3') as connection:
                connection.execute('BEGIN IMMEDIATE')
                self.assertEqual(call('peek', {'recipient': 'codex'}), (200, peek))
                connection.rollback()
            status, claimed = call('claim', {'recipient': 'codex', 'limit': 2, 'lease': 2})
            self.assertEqual(status, 200)
            first, second = claimed['items']
            self.assertEqual(call('release', receipt(first))[0], 200)
            self.assertEqual(call('ack', receipt(first))[0], 409)
            self.assertEqual(call('ack', receipt(second))[0], 200)
            replacement = call('claim', {'recipient': 'codex', 'lease': 2})[1]['items'][0]
            self.assertNotEqual(first['receipt'], replacement['receipt'])
            time.sleep(2.2)
            self.assertEqual(call('ack', receipt(replacement))[0], 409)
            fresh = call('claim', {'recipient': 'codex'})[1]['items'][0]
            self.assertEqual(call('ack', receipt(fresh))[0], 200)
            self.assertEqual(store.list_inbox(run['id'], 'codex', unread_only=True), [])
            reply = artifact_store.reply(comment['id'], 'New feedback', author='owner')
            self.assertEqual(call('peek', {'recipient': 'codex'})[1]['items'][0]['id'], reply['id'])

    def test_conversation_delivery_survives_restart_without_duplicates(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        with patch.object(artifact_store, 'state_dir', return_value=Path(self.env['AGENT_ARTIFACTS_DIR'])):
            artifact_store.publish('<p>review</p>', slug='review')
            comment = artifact_store.add_comment('review', 'Restart feedback', to=['codex'])
            reply = artifact_store.reply(comment['id'], 'New feedback', author='owner')
            run = store.create_run('Restart review', 'lead', [{'id': 'codex'}])
            first = store.post_message(run['id'], 'lead', 'codex', 'Team first')
            second = store.post_message(run['id'], 'lead', 'codex', 'Team second', thread_id=first)
        def call(action, body):
            return self.request('POST', '/v1/inbox/' + action, body)
        def receipt(item):
            return {'recipient': 'codex', **{k: item[k] for k in ('surface', 'sourceId', 'id', 'receipt')}}
        def conversation(thread_id):
            status, value = self.request('GET', '/v1/history/conversations?threadId=' + thread_id)
            self.assertEqual(status, 200, value)
            return {message['id'] for message in value['messages']}
        def pending():
            status, value = call('peek', {'recipient': 'codex'})
            self.assertEqual(status, 200, value)
            return sorted((item['surface'], item['sourceId'], item['id'], item.get('threadId'), item['state'])
                          for item in value['items'])
        team_thread = {'team:%s:%s' % (run['id'], event) for event in (first, second)}
        artifact_thread = {'artifact:review:' + comment['id'], 'artifact:review:' + reply['id']}
        self.assertEqual(conversation(first), team_thread)
        self.assertEqual(conversation(comment['id']), artifact_thread)
        status, claimed = call('claim', {'recipient': 'codex', 'limit': 10})
        self.assertEqual(status, 200, claimed)
        by_id = {item['id']: item for item in claimed['items']}
        self.assertEqual(set(by_id), {first, second, reply['id']})
        self.assertEqual(by_id[second]['threadId'], first)
        self.assertEqual(by_id[reply['id']]['threadId'], comment['id'])
        self.assertEqual(call('ack', receipt(by_id[reply['id']]))[0], 200)
        before_pending = pending()
        self.assertEqual({row[2] for row in before_pending}, {first, second})
        self.stop()
        self.start()
        self.assertEqual(conversation(first), team_thread)
        self.assertEqual(conversation(comment['id']), artifact_thread)
        self.assertEqual(pending(), before_pending)
        # An acknowledgment retried after restart succeeds once and redelivers nothing.
        self.assertEqual(call('ack', receipt(by_id[reply['id']]))[0], 200)
        self.assertEqual(pending(), before_pending)
        # A pending delivery released after restart is claimed and acked exactly once.
        second_item = by_id[second]
        self.assertEqual(call('release', receipt(second_item))[0], 200)
        status, reclaimed = call('claim', {'recipient': 'codex', 'limit': 10})
        self.assertEqual(status, 200, reclaimed)
        redelivered = [item for item in reclaimed['items'] if item['id'] == second]
        self.assertEqual(len(redelivered), 1)
        self.assertNotEqual(redelivered[0]['receipt'], second_item['receipt'])
        self.assertEqual(call('ack', receipt(redelivered[0]))[0], 200)
        self.assertEqual(call('ack', receipt(second_item))[0], 409)
        status, again = call('claim', {'recipient': 'codex', 'limit': 10})
        self.assertEqual(status, 200, again)
        self.assertEqual([item['id'] for item in again['items'] if item['id'] == second], [])
        self.assertEqual({row[2] for row in pending()}, {first})

    def test_delivery_relative_artifact_root(self):
        self.stop()
        relative = os.path.relpath(Path(self.tmp.name) / 'relative-artifacts', os.getcwd())
        self.env['AGENT_ARTIFACTS_DIR'] = relative
        self.start()
        with patch.object(artifact_store, 'state_dir', return_value=Path(relative)):
            artifact_store.publish('<p>review</p>', slug='review')
            artifact_store.add_comment('review', 'Feedback', to=['codex'])
            status, result = self.request('POST', '/v1/inbox/peek', {'recipient': 'codex'})
            self.assertEqual(status, 200, result)
            self.assertEqual(len(result['items']), 1)

    def test_owner_team_list_and_persisted_snapshot(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        status, empty = self.request('GET', '/v1/teams')
        self.assertEqual(status, 200)
        self.assertEqual(empty, {'teams': []})

        run = store.create_run('Persisted objective', 'lead', [
            {'id': 'codex', 'agentId': 'echo', 'role': 'worker',
             'harness': 'command', 'model': 'test-model'}])
        store.assign(run['id'], 'lead', 'codex', 'Implement the persisted feature')
        store.post_message(run['id'], 'lead', 'codex', 'Persisted message')
        # Reopen the fixture store to ensure the route reads its durable snapshot.
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        status, listing = self.request('GET', '/v1/teams')
        self.assertEqual(status, 200)
        self.assertEqual(len(listing['teams']), 1)
        self.assertEqual(listing['teams'][0]['id'], run['id'])
        self.assertEqual(listing['teams'][0]['objective'], 'Persisted objective')

        status, response = self.request('GET', '/v1/teams/' + run['id'])
        self.assertEqual(status, 200)
        snapshot = response['team']
        expected = store.main_view(run['id'])
        # The server adds what the current registry says about each worker, as src/server.py does.
        next(p for p in expected['participants'] if p['id'] == 'codex').update(
            communication='poll', roles=[], roleUnresolved=True,
            communicationCapabilities={'mode': 'poll', 'teamMessaging': True,
                                       'livePush': 'unknown', 'credentials': 'scoped_task'},
            communicationDegraded=False)
        self.assertEqual({key: snapshot[key] for key in expected}, expected)
        self.assertEqual(self.request('GET', '/v1/teams/not-a-team')[0], 404)

    def test_owner_create_team_persists_and_rejects_invalid_input(self):
        store_path = Path(self.tmp.name) / 'teams.sqlite3'
        self.assertFalse(store_path.exists())
        body = {
            'objective': 'Create through Rust',
            'participants': [{'id': 'codex', 'agentId': 'echo'}],
            'limits': {'max_messages': 12, 'max_concurrency': 2},
        }
        status, response = self.request('POST', '/v1/teams', body)
        self.assertEqual(status, 201, response)
        store = TeamStore(store_path)
        run_id = response['team']['id']
        expected = store.get_run(run_id)
        # The create response now carries the same registry describe as GET.
        next(p for p in expected['participants'] if p['id'] == 'codex').update(
            communication='poll', roles=[], roleUnresolved=True,
            communicationCapabilities={'mode': 'poll', 'teamMessaging': True,
                                       'livePush': 'unknown', 'credentials': 'scoped_task'},
            communicationDegraded=False)
        self.assertEqual(response['team'], expected)

        assignment = store.assign(run_id, 'lead', 'codex', 'Persisted from Python fixture')
        status, snapshot = self.request('GET', '/v1/teams/' + run_id)
        self.assertEqual(status, 200)
        self.assertEqual(snapshot['team']['assignments'][0]['id'], assignment)
        self.assertEqual(snapshot['team']['assignments'][0]['text'], 'Persisted from Python fixture')

        count_before = len(store.list_runs())
        invalid_agent = dict(body, participants=[{'id': 'bad-agent', 'agentId': 'missing'}])
        self.assertEqual(self.request('POST', '/v1/teams', invalid_agent)[0], 400)
        invalid_limits = dict(body, limits={'max_messages': 0})
        self.assertEqual(self.request('POST', '/v1/teams', invalid_limits)[0], 400)
        self.assertEqual(len(store.list_runs()), count_before)

    def test_read_only_team_database_serves_inbox_and_refuses_messages(self):
        database = Path(self.tmp.name) / 'teams.sqlite3'
        run = TeamStore(database).create_run('Read only', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        path = '/v1/teams/' + run['id']
        database.chmod(0o444)
        self.addCleanup(database.chmod, 0o600)
        status, inbox = self.request('GET', path + '/inbox')
        self.assertEqual(status, 200, inbox)
        status, refused = self.request('POST', path + '/messages', {'recipientId': 'codex', 'body': 'hello'})
        self.assertEqual((status, refused['error']), (500, 'team_persistence_error'), refused)
        self.assertIn('readonly', refused['message'])

    def test_delivery_claim_waits_for_a_busy_team_database(self):
        database = Path(self.tmp.name) / 'teams.sqlite3'
        run = TeamStore(database).create_run('Busy', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        status, sent = self.request('POST', '/v1/teams/%s/messages' % run['id'],
                                    {'recipientId': 'codex', 'body': 'hello'})
        self.assertEqual(status, 200, sent)
        other = sqlite3.connect(database, check_same_thread=False)
        self.addCleanup(other.close)
        other.execute('BEGIN IMMEDIATE')
        # Longer than the 5 s delivery used on its own, shorter than the shared 10 s.
        release = threading.Timer(6.5, other.rollback)
        release.start()
        self.addCleanup(release.join)
        status, claimed = self.request('POST', '/v1/inbox/claim', {'recipient': 'codex'}, timeout=15)
        self.assertEqual(status, 200, claimed)
        self.assertEqual([item['body'] for item in claimed['items']], ['hello'])

    def test_owner_team_message_inbox_ack_round_trip(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Message round trip', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        run_id = run['id']
        status, sent = self.request('POST', '/v1/teams/' + run_id + '/messages', {
            'recipientId': 'codex', 'body': 'Owner to worker',
        })
        self.assertEqual(status, 200, sent)
        worker_inbox = store.list_inbox(run_id, 'codex', unread_only=True)
        self.assertEqual(len(worker_inbox), 1)
        self.assertEqual(worker_inbox[0]['body'], 'Owner to worker')
        owner_event_id = worker_inbox[0]['id']

        reply_id = store.post_message(run_id, 'codex', 'lead', 'Worker to owner',
                                      thread_id=owner_event_id)
        self.assertEqual(store.list_inbox(run_id, 'lead', unread_only=True)[0]['id'], reply_id)
        status, inbox = self.request('GET', '/v1/teams/' + run_id + '/inbox?unreadOnly=true')
        self.assertEqual(status, 200)
        self.assertEqual([event['id'] for event in inbox['events']], [reply_id])

        status, ack = self.request('POST', '/v1/teams/' + run_id + '/ack', {'eventId': reply_id})
        self.assertEqual(status, 200)
        self.assertEqual(ack['eventId'], reply_id)
        self.assertIsNotNone(ack['acknowledged'])
        self.assertEqual(self.request('GET', '/v1/teams/' + run_id + '/inbox?unreadOnly=true'),
                         (200, {'events': []}))

        status, _ = self.request('POST', '/v1/teams/' + run_id + '/messages', {
            'recipientId': 'codex', 'body': 'Invalid thread', 'threadId': 'missing-thread',
        })
        self.assertEqual(status, 404)
        self.assertEqual(self.request('POST', '/v1/teams/' + run_id + '/messages', {
            'recipientId': 'missing-worker', 'body': 'Invalid recipient',
        })[0], 400)
        self.assertEqual(self.request('POST', '/v1/teams/' + run_id + '/ack', {
            'eventId': 'missing-event',
        })[0], 404)

    def test_team_request_replies_resolve_only_their_target(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Request replies', 'lead', [
            {'id': 'codex', 'agentId': 'echo'}, {'id': 'maya', 'agentId': 'echo'}])
        run_id = run['id']
        base = '/v1/teams/' + run_id
        assignment_id = store.assign(run_id, 'lead', 'codex', 'Reply fixture work')

        def mint(participant):
            status, minted = self.request('POST', base + '/credentials',
                                          {'participantId': participant})
            self.assertEqual(status, 201, minted)
            return minted['token']

        def event_id(response, body):
            matches = [e for e in response['team']['events'] if e['body'] == body]
            self.assertEqual(len(matches), 1, response)
            return matches[0]

        def requests(token=TOKEN):
            status, body = self.request('GET', base + '/requests', token=token)
            self.assertEqual(status, 200, body)
            return {r['id']: r for r in body['requests']}

        def event_count():
            return len(store.get_run(run_id)['events'])

        codex_token = mint('codex')
        maya_token = mint('maya')
        status, sent = self.request('POST', base + '/messages', {
            'recipientId': 'lead', 'body': 'Which API version?',
            'kind': 'question', 'assignmentId': assignment_id,
        }, token=codex_token)
        self.assertEqual(status, 200, sent)
        question = event_id(sent, 'Which API version?')
        self.assertEqual(question['thread_id'], question['id'])

        status, sent = self.request('POST', base + '/messages', {
            'recipientId': 'lead', 'body': 'Blocked on credentials',
            'requestKind': 'blocker', 'assignmentId': assignment_id,
        }, token=codex_token)
        self.assertEqual(status, 200, sent)
        blocker = event_id(sent, 'Blocked on credentials')

        status, sent = self.request('POST', base + '/messages', {
            'recipientId': 'codex', 'body': 'Please review the diff',
            'requestKind': 'review_request',
        })
        self.assertEqual(status, 200, sent)
        review = event_id(sent, 'Please review the diff')

        status, sent = self.request('POST', base + '/messages', {
            'recipientId': 'codex', 'body': 'Plain note',
        })
        self.assertEqual(status, 200, sent)
        plain = event_id(sent, 'Plain note')

        with sqlite3.connect(Path(self.tmp.name) / 'teams.sqlite3') as db:
            db.execute("INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,body,created)"
                       " VALUES('auto-turn',?,'attempt','relay','lead','auto-turn','{}',0)", (run_id,))

        lead_requests = requests()
        self.assertEqual(set(lead_requests), {question['id'], blocker['id'], review['id']})
        self.assertEqual(lead_requests[question['id']]['request_kind'], 'question')
        self.assertEqual(lead_requests[blocker['id']]['request_kind'], 'blocker')
        self.assertEqual(lead_requests[review['id']]['request_kind'], 'review_request')
        self.assertEqual(set(requests(codex_token)), set(lead_requests))
        self.assertEqual(requests(maya_token), {})
        self.assertEqual(self.request('GET', base + '/requests', token='wrong')[0], 403)

        before = event_count()
        status, denied = self.request('POST', base + '/messages', {
            'recipientId': 'codex', 'body': 'Maya answer', 'replyTo': question['id'],
        }, token=maya_token)
        self.assertEqual((status, denied['error']), (403, 'not_reply_recipient'), denied)
        status, denied = self.request('POST', base + '/messages', {
            'recipientId': 'lead', 'body': 'Bad kind', 'requestKind': 'urgent',
            'assignmentId': assignment_id,
        }, token=codex_token)
        self.assertEqual((status, denied['error']), (400, 'invalid_request_kind'), denied)
        status, denied = self.request('POST', base + '/messages', {
            'recipientId': 'codex', 'body': 'Wrong thread', 'replyTo': blocker['id'],
            'threadId': 'elsewhere',
        })
        self.assertEqual((status, denied['error']), (400, 'thread_mismatch'), denied)
        status, denied = self.request('POST', base + '/messages', {
            'recipientId': 'maya', 'body': 'Wrong recipient', 'replyTo': blocker['id'],
        })
        self.assertEqual((status, denied['error']), (400, 'reply_recipient_mismatch'), denied)
        status, denied = self.request('POST', base + '/messages', {
            'recipientId': 'lead', 'body': 'Not a request', 'replyTo': plain['id'],
        }, token=codex_token)
        self.assertEqual((status, denied['error']), (400, 'not_a_request'), denied)
        self.assertEqual(event_count(), before)

        other = store.create_run('Other team', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        other_events = len(store.get_run(other['id'])['events'])
        status, denied = self.request('POST', '/v1/teams/' + other['id'] + '/messages', {
            'recipientId': 'lead', 'body': 'Cross-team answer', 'replyTo': question['id'],
        })
        self.assertEqual((status, denied['error']), (404, 'reply_not_found'), denied)
        self.assertEqual(len(store.get_run(other['id'])['events']), other_events)
        self.assertEqual(set(requests()), set(lead_requests))

        status, answered = self.request('POST', base + '/messages', {
            'recipientId': 'codex', 'body': 'Use v2', 'replyTo': question['id'],
        })
        self.assertEqual(status, 200, answered)
        answer = event_id(answered, 'Use v2')
        self.assertEqual(answer['thread_id'], question['thread_id'])
        self.assertEqual(answer['reply_to'], question['id'])
        self.assertEqual(set(requests()), {blocker['id'], review['id']})

        before = event_count()
        status, denied = self.request('POST', base + '/messages', {
            'recipientId': 'codex', 'body': 'Second answer', 'replyTo': question['id'],
        })
        self.assertEqual((status, denied['error']), (409, 'request_resolved'), denied)
        self.assertEqual(event_count(), before)

        status, sent = self.request('POST', base + '/messages', {
            'recipientId': 'lead', 'body': 'Review finished', 'replyTo': review['id'],
        }, token=codex_token)
        self.assertEqual(status, 200, sent)
        review_reply = event_id(sent, 'Review finished')
        self.assertEqual(review_reply['thread_id'], review['thread_id'])
        self.assertEqual(review_reply['reply_to'], review['id'])
        self.assertEqual(set(requests()), {blocker['id']})

        status, history = self.request(
            'GET', '/v1/history/conversations?teamId=' + run_id + '&limit=200')
        self.assertEqual(status, 200, history)
        by_id = {m['id']: m for m in history['messages']}
        question_view = by_id['team:' + run_id + ':' + question['id']]
        self.assertEqual(question_view['requestKind'], 'question')
        self.assertEqual(question_view['status'], 'answered')
        self.assertEqual(by_id['team:' + run_id + ':' + answer['id']]['replyTo'], question['id'])
        self.assertEqual(by_id['team:' + run_id + ':' + blocker['id']]['status'], 'pending')

    def test_owner_assignment_persists_and_dependency_cycle_is_atomic(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Assignment route', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        run_id = run['id']
        status, created = self.request('POST', '/v1/teams/' + run_id + '/assignments', {
            'participantId': 'codex', 'assignment': 'First assignment',
        })
        self.assertEqual(status, 200, created)
        persisted = store.get_run(run_id)['assignments'][0]
        self.assertEqual(persisted['text'], 'First assignment')
        self.assertEqual(persisted['revision'], 1)
        assignment_id = persisted['id']
        self.assertEqual(created['team']['assignments'][0]['id'], assignment_id)

        status, failed = self.request('POST', '/v1/teams/' + run_id + '/assignments', {
            'participantId': 'codex', 'assignment': 'Should not replace',
            'dependencies': [assignment_id],
        })
        self.assertEqual(status, 400)
        self.assertEqual(failed['error'], 'invalid_dependencies')
        unchanged = store.get_run(run_id)['assignments'][0]
        self.assertEqual(unchanged['id'], assignment_id)
        self.assertEqual(unchanged['revision'], 1)
        self.assertEqual(unchanged['text'], 'First assignment')

    def test_owner_team_phase_approval_close_and_reopen(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Phase transitions', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        run_id = run['id']
        phase_url = '/v1/teams/' + run_id + '/phase'
        status, _ = self.request('POST', phase_url, {'phase': 'build'})
        self.assertEqual(status, 409)
        current = store.get_run(run_id)
        self.assertEqual(current['phase'], 'exploration')
        self.assertFalse(current['approved'])

        status, _ = self.request('POST', phase_url, {
            'phase': 'specification', 'spec': 'Approved specification', 'approved': True,
        })
        self.assertEqual(status, 200)
        current = store.get_run(run_id)
        self.assertEqual(current['phase'], 'specification')
        self.assertEqual(current['spec'], 'Approved specification')
        self.assertTrue(current['approved'])

        self.assertEqual(self.request('POST', phase_url, {'phase': 'build'})[0], 200)
        self.assertEqual(store.get_run(run_id)['phase'], 'build')
        self.assertEqual(self.request('POST', '/v1/teams/' + run_id + '/close', {
            'summary': 'Build complete',
        })[0], 200)
        closed = store.get_run(run_id)
        self.assertEqual(closed['phase'], 'complete')
        self.assertTrue(closed['closed'])

        self.assertEqual(self.request('POST', '/v1/teams/' + run_id + '/reopen', {
            'phase': 'review', 'summary': 'Follow-up review',
        })[0], 200)
        reopened = store.get_run(run_id)
        self.assertEqual(reopened['phase'], 'review')
        self.assertFalse(reopened['closed'])

    def test_team_research_and_review_require_and_apply_readonly_profile(self):
        # This relay holds the owner token in its environment, which a team's open port would expose.
        sandbox = sys.platform == 'darwin' and os.access('/usr/bin/sandbox-exec', os.X_OK)
        refusals = {
            'echo': (400, 'read_only_unsupported'), 'http': (400, 'read_only_unsupported'),
            'sandboxed': (409, 'team_owner_token_exposed') if sandbox else (400, 'read_only_unsupported'),
            'rootless': (400, 'cwd_required' if sandbox else 'read_only_unsupported'),
        }
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        for purpose in ('research', 'review'):
            for agent in (*refusals, 'readonly', 'readonly-command'):
                with self.subTest(purpose=purpose, agent=agent):
                    run = store.create_run('Read-only dispatch', 'lead', [{'id': 'worker', 'agentId': agent}])
                    run_id = run['id']
                    if purpose == 'review':
                        store.set_phase(run_id, 'lead', 'review')
                    assignment = store.assign(run_id, 'lead', 'worker', 'Inspect', purpose=purpose)
                    status, result = self.request('POST', '/v1/teams/' + run_id + '/dispatch',
                                                  {'assignmentId': assignment, 'requestId': 'request'})
                    if agent in refusals:
                        self.assertEqual((status, result['error']), refusals[agent], result)
                        self.assertEqual(store.list_attempts(run_id), [])
                        continue
                    self.assertEqual(status, 202, result)
                    task_id = result['attempt']['task_id']
                    task = self.wait({'id': task_id})
                    self.assertEqual(task['status'], 'completed', task)
                    self.assertEqual(task['readOnly'], True)
                    if agent == 'readonly':
                        self.assertEqual(json.loads(task['output']), ['--read-only'])
                    else:
                        self.assertTrue(task['output'].startswith('--read-only -- '), task)

    def test_owner_recovery_handoff_launches_successor(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Recovery', 'lead', [
            {'id': 'first', 'agentId': 'readonly'},
            {'id': 'second', 'agentId': 'readonly-command'}])
        path = '/v1/teams/' + run['id']
        assignment = store.assign(run['id'], 'lead', 'first', 'Inspect', purpose='research')
        status, dispatched = self.request('POST', path + '/dispatch', {'assignmentId': assignment})
        self.assertEqual(status, 202, dispatched)
        self.wait({'id': dispatched['attempt']['task_id']})
        prior = dispatched['attempt']['id']
        with sqlite3.connect(Path(self.tmp.name) / 'teams.sqlite3') as db:
            db.execute("UPDATE attempts SET status='failed', outcome='confirmed_failure' WHERE id=?", (prior,))
        body = {'assignmentId': assignment, 'attemptId': prior, 'action': 'handoff', 'participantId': 'second'}
        status, recovered = self.request('POST', path + '/recovery', body)
        self.assertEqual(status, 202, recovered)
        successor = recovered['attempt']
        self.assertEqual(successor['worker'], 'second')
        self.assertTrue(successor['task_id'], recovered)
        task = self.wait({'id': successor['task_id']})
        self.assertEqual(task['status'], 'completed', task)
        self.assertTrue(task['output'].startswith('--read-only -- '), task)
        status, replay = self.request('POST', path + '/recovery', body)
        self.assertEqual(status, 200, replay)
        self.assertEqual(replay['attempt']['id'], successor['id'])
        self.assertEqual(len(store.list_attempts(run['id'])), 2)

    def test_native_team_dispatch_approval_and_request_replay(self):
        self.init_dispatch_repo()
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Dispatch', 'lead', [{'id': 'codex', 'agentId': 'team-worker'}])
        run_id = run['id']
        base = '/v1/teams/' + run_id
        assignment_id = store.assign(run_id, 'lead', 'codex', 'echo this assignment')

        status, blocked = self.request('POST', base + '/dispatch', {
            'assignmentId': assignment_id, 'requestId': 'dispatch-replay'})
        self.assertEqual(status, 409, blocked)
        self.assertEqual(blocked['error'], 'phase_gate')
        self.assertEqual(store.list_attempts(run_id), [])
        worktrees = Path(self.env['AGENT_RELAY_STATE_DIR']) / 'worktrees'
        self.assertFalse(worktrees.exists() and any(worktrees.iterdir()))

        store.set_phase(run_id, 'lead', 'specification', 'Approved spec', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        no_provenance = self.request('POST', base + '/dispatch', {
            'assignmentId': assignment_id, 'requestId': 'dispatch-missing-provenance'})
        self.assertEqual(no_provenance[0], 400, no_provenance)
        self.assertEqual(no_provenance[1]['error'], 'worktree_required')
        outside = Path(self.tmp.name) / 'outside-repo'
        subprocess.run(['git', 'clone', '--quiet', '--local', str(self.source_repo), str(outside)], check=True)
        branch_before = subprocess.check_output(['git', '-C', str(outside), 'branch', '--list'], text=True)
        worktrees_before = subprocess.check_output(['git', '-C', str(outside), 'worktree', 'list', '--porcelain'], text=True)
        disallowed = self.request('POST', base + '/dispatch', {
            'assignmentId': assignment_id, 'requestId': 'dispatch-disallowed-root',
            'sourceRepo': str(outside), 'baseCommit': self.source_commit})
        self.assertEqual(disallowed[0], 403, disallowed)
        self.assertEqual(disallowed[1]['error'], 'source_repo_not_allowed')
        self.assertEqual(subprocess.check_output(['git', '-C', str(outside), 'branch', '--list'], text=True), branch_before)
        self.assertEqual(subprocess.check_output(['git', '-C', str(outside), 'worktree', 'list', '--porcelain'], text=True), worktrees_before)
        self.assertEqual(store.list_attempts(run_id), [])
        body = {'assignmentId': assignment_id, 'requestId': 'dispatch-replay',
                'sourceRepo': str(self.source_repo), 'baseCommit': self.source_commit}
        status, dispatched = self.request('POST', base + '/dispatch', body)
        self.assertIn(status, (200, 202), dispatched)
        attempt_id = dispatched['attempt']['id']
        status, replay = self.request('POST', base + '/dispatch', body)
        self.assertIn(status, (200, 202), replay)
        self.assertEqual(replay['attempt']['id'], attempt_id)

        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            status, attempts = self.request('GET', base + '/attempts')
            self.assertEqual(status, 200)
            matching = [item for item in attempts['attempts'] if item['id'] == attempt_id]
            if matching and matching[0]['status'] in ('completed', 'failed', 'cancelled', 'timed_out'):
                break
            time.sleep(.05)
        self.assertEqual(len(matching), 1, attempts)
        self.assertEqual(matching[0]['status'], 'completed', matching[0].get('result'))
        result = matching[0]['result']
        output = json.loads(result['output'])
        self.assertEqual(output['ownTeamStatus'], 200)
        self.assertTrue(output['participantMatches'])
        self.assertIn(output['taskSubmitStatus'], (401, 403))
        from team_worktrees import _owned_path
        expected_cwd = _owned_path(Path(self.env['AGENT_RELAY_STATE_DIR']), run_id, 'codex').resolve()
        worker_cwd = Path(output['cwd']).resolve()
        self.assertEqual(worker_cwd, expected_cwd)
        self.assertEqual(subprocess.check_output(['git', '-C', str(self.source_repo), 'rev-parse', 'HEAD'], text=True).strip(), self.source_commit)
        self.assertEqual(replay['attempt']['id'], attempt_id)
        linked_worktrees = subprocess.check_output(
            ['git', '-C', str(self.source_repo), 'worktree', 'list', '--porcelain'], text=True)
        self.assertEqual(sum(line.startswith('worktree ') for line in linked_worktrees.splitlines()), 2,
                         linked_worktrees)
        python_attempts = store.list_attempts(run_id)
        self.assertEqual(len(python_attempts), 1, python_attempts)
        self.assertEqual(python_attempts[0]['id'], attempt_id)

    def test_owner_inspects_checkpoint_without_changing_assignment(self):
        self.init_dispatch_repo()
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Checkpoint', 'lead', [{'id': 'codex', 'agentId': 'team-worker'}])
        run_id = run['id']
        assignment_id = store.assign(run_id, 'lead', 'codex', 'edit')
        store.set_phase(run_id, 'lead', 'specification', 'Approved', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        path = '/v1/teams/' + run_id
        status, dispatched = self.request('POST', path + '/dispatch', {
            'assignmentId': assignment_id, 'requestId': 'inspect',
            'sourceRepo': str(self.source_repo), 'baseCommit': self.source_commit})
        self.assertIn(status, (200, 202), dispatched)
        before = store.get_run(run_id)
        checkpoint = path + '/checkpoint'
        self.assertEqual(self.request('POST', checkpoint, {}, token=None)[0], 401)
        self.assertEqual(self.request('POST', checkpoint, {}, token='wrong')[0], 403)
        self.assertEqual(self.request('GET', checkpoint)[0], 405)
        status, result = self.request('POST', path + '/checkpoint', {'assignmentId': assignment_id})
        self.assertEqual(status, 200, result)
        self.assertEqual(result['checkpoint']['commit'], self.source_commit)
        self.assertEqual(result['checkpoint']['unsafe'], [])
        self.assertEqual(store.get_run(run_id)['assignments'], before['assignments'])
        self.assertEqual(self.request('POST', path + '/checkpoint', {'assignmentId': 'missing'})[0], 404)

    def test_native_team_dispatch_applies_source_workspace_policy(self):
        self.init_dispatch_repo()
        script = ("import delegation_preferences as p; "
                  "p.set_policy({'timeoutMs': 200}, workspace=" + repr(str(self.source_repo)) + ")")
        env = dict(self.env, PYTHONPATH=str(ROOT / 'src'))
        subprocess.run([sys.executable, '-c', script], env=env, check=True)
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Scoped dispatch', 'lead', [{'id': 'codex', 'agentId': 'slow-team-worker'}])
        run_id = run['id']
        assignment = store.assign(run_id, 'lead', 'codex', 'take a long time')
        store.set_phase(run_id, 'lead', 'specification', 'Approved', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        status, dispatched = self.request('POST', '/v1/teams/' + run_id + '/dispatch', {
            'assignmentId': assignment, 'sourceRepo': str(self.source_repo), 'baseCommit': self.source_commit})
        self.assertEqual(status, 202, dispatched)
        task = self.request('GET', '/v1/tasks/' + dispatched['attempt']['task_id'])[1]
        self.assertEqual(task['timeoutMs'], 200)
        self.assertNotEqual(Path(task['cwd']).resolve(), self.source_repo.resolve())
        self.assertEqual(self.wait(task)['status'], 'timed_out')

    def test_running_team_token_stays_revoked_after_reopen(self):
        self.init_dispatch_repo()
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Revoke running worker', 'lead', [
            {'id': 'codex', 'agentId': 'slow-team-worker'}])
        run_id = run['id']
        assignment = store.assign(run_id, 'lead', 'codex', 'take a long time')
        store.set_phase(run_id, 'lead', 'specification', 'Approved', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        path = '/v1/teams/' + run_id
        status, result = self.request('POST', path + '/dispatch', {
            'assignmentId': assignment, 'sourceRepo': str(self.source_repo),
            'baseCommit': self.source_commit})
        self.assertIn(status, (200, 202), result)
        deadline = time.monotonic() + 5
        while not self.team_token_file.exists() and time.monotonic() < deadline:
            time.sleep(.05)
        self.assertTrue(self.team_token_file.exists(), 'worker did not start')
        token = self.team_token_file.read_text()
        self.assertEqual(self.request('GET', path, token=token)[0], 200)
        self.assertEqual(self.request('POST', path + '/close', {'summary': 'Done'})[0], 200)
        self.assertIn(self.request('GET', path, token=token)[0], (401, 403))
        self.assertEqual(self.request('POST', path + '/reopen', {'phase': 'review'})[0], 200)
        self.assertIn(self.request('GET', path, token=token)[0], (401, 403))
        self.assertEqual(self.request('GET', path)[0], 200)

    def test_owner_lead_cancel_requests_running_task_stop_and_revokes_access(self):
        self.init_dispatch_repo()
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Cancel', 'lead', [{'id': 'worker', 'agentId': 'slow-team-worker'}])
        assignment = store.assign(run['id'], 'lead', 'worker', 'edit')
        store.set_phase(run['id'], 'lead', 'specification', 'Approved', approved=True)
        store.set_phase(run['id'], 'lead', 'build')
        path = '/v1/teams/' + run['id']
        status, dispatched = self.request('POST', path + '/dispatch', {
            'assignmentId': assignment, 'sourceRepo': str(self.source_repo), 'baseCommit': self.source_commit})
        self.assertEqual(status, 202, dispatched)
        deadline = time.monotonic() + 5
        while not self.team_token_file.exists() and time.monotonic() < deadline:
            time.sleep(.05)
        self.assertTrue(self.team_token_file.exists())
        token = self.team_token_file.read_text()
        self.assertEqual(self.request('GET', path, token=token)[0], 200)
        status, cancelled = self.request('POST', path + '/lead/cancel', {})
        self.assertEqual(status, 200, cancelled)
        self.assertEqual(cancelled['cancellationRequests'], {'attempted': 1, 'failed': 0, 'stopConfirmed': False})
        self.assertIn(self.request('GET', path, token=token)[0], (401, 403))
        task = self.wait({'id': dispatched['attempt']['task_id']})
        self.assertEqual(task['status'], 'cancelled', task)
        self.assertEqual(task['cancellation'], 'process_signal', task)
        self.assertEqual(store.list_attempts(run['id'])[0]['status'], 'cancelled')

    def test_resume_after_restart_preserves_checkpoint_when_stop_unverified(self):
        self.init_dispatch_repo()
        (self.source_repo / '.git' / 'info' / 'exclude').write_text('ignored\n')
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Resume', 'lead', [{'id': 'codex', 'agentId': 'slow-team-worker'}])
        run_id = run['id']
        assignment = store.assign(run_id, 'lead', 'codex', 'edit')
        store.set_phase(run_id, 'lead', 'specification', 'Approved', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        path = '/v1/teams/' + run_id
        status, result = self.request('POST', path + '/dispatch', {
            'assignmentId': assignment, 'sourceRepo': str(self.source_repo),
            'baseCommit': self.source_commit})
        self.assertIn(status, (200, 202), result)
        prior = result['attempt']['id']
        deadline = time.monotonic() + 5
        while not self.team_token_file.exists() and time.monotonic() < deadline:
            time.sleep(.05)
        self.assertTrue(self.team_token_file.exists(), 'worker did not start')
        from team_worktrees import _owned_path
        tree = _owned_path(Path(self.tmp.name), run_id, 'codex')
        (tree / 'change').write_text('checkpoint')
        subprocess.run(['git', '-C', str(tree), 'add', 'change'], check=True)
        subprocess.run(['git', '-C', str(tree), 'commit', '-qm', 'checkpoint'], check=True)
        checkpoint = subprocess.check_output(['git', '-C', str(tree), 'rev-parse', 'HEAD'], text=True).strip()
        self.stop()
        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        agents = json.loads(agents_path.read_text())
        next(a for a in agents['agents'] if a['id'] == 'slow')['args'] = ['-c', 'sleep 30; echo "$0"']
        agents_path.write_text(json.dumps(agents))
        self.env['AGENT_RELAY_MAX_TASKS'] = '1'
        native = Path(self.env['AGENT_RELAY_PREFERENCES_FILE']).with_name('preferences.native.json')
        native.write_text(json.dumps({'version': 1, 'policies': {'global': {
            'changes': {'recovery': {'mode': 'ask', 'maxRetries': 3}},
            'expiresAt': None}}, 'proposals': []}))
        self.start()
        self.assertEqual(store.list_attempts(run_id)[0]['status'], 'interrupted')
        status, refused = self.request('POST', path + '/recovery', {
            'assignmentId': assignment, 'attemptId': prior, 'action': 'confirm_stop'})
        self.assertEqual(status, 409, refused)
        self.assertIn(refused['error'], ('recovery_writer_alive', 'recovery_stop_unverified'))
        status, refused = self.request('POST', path + '/resume', {'assignmentId': assignment})
        self.assertEqual(status, 409, refused)
        self.assertIn(refused['error'], ('recovery_writer_alive', 'recovery_stop_unverified'))
        self.assertEqual(len(store.list_attempts(run_id)), 1)
        self.assertEqual(store.get_run(run_id)['assignments'][0]['revision'], 1)
        self.assertEqual(subprocess.check_output(
            ['git', '-C', str(tree), 'rev-parse', 'HEAD'], text=True).strip(), checkpoint)
        self.assertEqual((tree / 'change').read_text(), 'checkpoint')

    def _auto_resume_fixture(self, objective):
        self.init_dispatch_repo()
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run(objective, 'lead', [{'id': 'codex', 'agentId': 'slow-team-worker'}],
                               limits={'auto_resume': True})
        run_id = run['id']
        assignment = store.assign(run_id, 'lead', 'codex', 'edit')
        store.set_phase(run_id, 'lead', 'specification', 'Approved', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        path = '/v1/teams/' + run_id
        status, dispatched = self.request('POST', path + '/dispatch', {
            'assignmentId': assignment, 'sourceRepo': str(self.source_repo),
            'baseCommit': self.source_commit})
        self.assertEqual(status, 202, dispatched)
        deadline = time.monotonic() + 5
        while not self.team_token_file.exists() and time.monotonic() < deadline:
            time.sleep(.05)
        self.assertTrue(self.team_token_file.exists(), 'worker did not start')
        from team_worktrees import _owned_path
        tree = _owned_path(Path(self.tmp.name), run_id, 'codex')
        (tree / 'checkpoint').write_text('checkpoint')
        subprocess.run(['git', '-C', str(tree), 'add', 'checkpoint'], check=True)
        subprocess.run(['git', '-C', str(tree), 'commit', '-qm', 'checkpoint'], check=True)
        self.stop()
        return store, run_id, assignment, path, dispatched['attempt']['id'], tree

    def test_health_and_agents_report_the_same_build_revision(self):
        health_status, health = self.request('GET', '/healthz', token=None)
        agent_status, agents = self.request('GET', '/v1/agents')
        self.assertEqual((health_status, agent_status), (200, 200))
        commit = health['revision']['commit']
        self.assertEqual(agents['revision']['commit'], commit)
        if commit is not None:
            self.assertRegex(commit, r'^[0-9a-f]{40}$')
        expected = os.environ.get('RELAY_EXPECTED_BUILD_COMMIT')
        if expected:
            self.assertEqual(commit, expected)

    def test_native_drain_counts_ownership_replay_and_python_client(self):
        import update_drain
        import update_transaction as tx
        from urllib.parse import urlencode
        revision = self.request('GET', '/healthz', token=None)[1]['revision']['commit']
        self.assertRegex(revision, r'^[0-9a-f]{40}$')
        task_request = {'agentId': 'slow', 'input': 'first', 'requestId': 'drain-replay'}
        status, first = self.request('POST', '/v1/tasks', task_request)
        self.assertEqual(status, 202)
        self.wait(first, ('running',))
        second = self.submit('slow', 'second')
        self.assertEqual(self.request('GET', '/v1/tasks/' + second['id'])[1]['status'], 'queued')
        body = {'transactionId': 'txn', 'revision': revision, 'requestId': 'create'}
        self.assertEqual(self.request('POST', '/v1/admin/update/drain', body, token='wrong')[0], 403)
        status, hold = self.request('POST', '/v1/admin/update/drain', body)
        self.assertEqual(status, 200)
        self.assertEqual((hold['active'], hold['queued']), (1, 1))
        self.assertFalse(hold['quiesced'])
        self.assertNotIn('createdHere', hold)
        replay = self.request('POST', '/v1/admin/update/drain', body)[1]
        self.assertTrue(replay['reacquired'])
        self.assertTrue(replay['recovered'])
        self.assertEqual(replay['capability'], hold['capability'])
        other = self.request('POST', '/v1/admin/update/drain', {**body, 'requestId': 'other'})[1]
        self.assertTrue(other['reacquired'])
        self.assertFalse(other['recovered'])
        self.assertNotIn('capability', other)
        self.assertEqual(self.request('POST', '/v1/admin/update/drain', {**body, 'transactionId': 'foreign'})[1]['error'], 'drain_held')
        status, repeated = self.request('POST', '/v1/tasks', task_request)
        self.assertEqual(status, 200)
        self.assertEqual(repeated['id'], first['id'])
        status, queued = self.request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'new'})
        self.assertEqual(status, 202)
        self.assertTrue(queued['durableQueued'])
        for path, data in [('/v1/workflows', {'steps': []}), ('/v1/teams/run/dispatch', {})]:
            status, blocked = self.request('POST', path, data)
            self.assertEqual((status, blocked['error']), (503, 'drain_active'))
        wrong = {'transactionId': 'txn', 'revision': revision, 'capability': '0' * 64}
        self.assertEqual(self.request('DELETE', '/v1/admin/update/drain', wrong)[0], 403)
        params = {'transactionId': 'txn', 'revision': revision, 'capability': hold['capability']}
        self.assertEqual(self.request('GET', '/v1/admin/update/drain?' + urlencode(params))[1]['held'], True)
        self.assertEqual(self.wait(first)['status'], 'completed')
        self.assertEqual(self.wait(second)['status'], 'completed')
        self.assertTrue(self.request('GET', '/v1/admin/update/drain?' + urlencode(params))[1]['quiesced'])
        # Releasing a drain must not clear a separately persisted update barrier.
        state = Path(self.tmp.name) / 'agent-relay'
        state.mkdir(mode=0o700)
        device = state / 'device-id'
        device.write_text('a' * 32)
        device.chmod(0o600)
        tx._write_journal(state, dict(schema=tx.TRANSACTION_SCHEMA, transactionId='update',
                          phase='prepared', revision=revision,
                          binding=tx.install_fingerprint(state), evidence=[]))
        self.assertTrue(self.request('POST', '/v1/admin/update/state')[1]['admissionClosed'])
        self.assertEqual(self.request('DELETE', '/v1/admin/update/drain', params)[0], 200)
        self.assertEqual(self.request('GET', '/v1/admin/update/drain?' + urlencode(params))[1]['error'], 'drain_not_held')
        status, queued_barrier = self.request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'new'})
        self.assertEqual(status, 202)
        self.assertTrue(queued_barrier['durableQueued'])
        (state / 'update' / tx.JOURNAL_NAME).unlink()
        (state / 'update' / tx.BARRIER_NAME).unlink()
        self.assertFalse(self.request('POST', '/v1/admin/update/state')[1]['admissionClosed'])
        base = 'http://127.0.0.1:%d' % self.port
        acquired = update_drain.acquire_drain(base, 'python-client', token=TOKEN)
        self.assertTrue(acquired['createdHere'])
        self.assertTrue(update_drain.drain_status(base, 'python-client', token=TOKEN,
                        revision=revision, capability=acquired['capability'])['quiesced'])
        update_drain.release_drain(base, 'python-client', token=TOKEN,
                                   revision=revision, capability=acquired['capability'])
        self.assertEqual(self.request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'open'})[0], 202)

    def test_intake_storage_full_returns_507_without_acknowledgement(self):
        # Restart the daemon with the test-only storage fault injected.
        self.stop()
        self.env['AGENT_RELAY_INTAKE_FAULT'] = 'storage_full'
        self.start()
        status, body = self.request('POST', '/v1/tasks',
                                     {'agentId': 'echo', 'input': 'full', 'requestId': 'fault-507'})
        self.assertEqual((status, body.get('error')), (507, 'intake_storage_full'))
        _, tasks = self.request('GET', '/v1/tasks')
        self.assertEqual(tasks.get('tasks'), [], 'rejected submission created no task')
        status_body = self.request('GET', '/v1/status')[1]
        self.assertEqual(status_body.get('durableQueued'), 0)
        # Fault cleared: the same submission is accepted (retry contract).
        self.stop()
        self.env.pop('AGENT_RELAY_INTAKE_FAULT', None)
        self.start()
        status, created = self.request('POST', '/v1/tasks',
                                        {'agentId': 'echo', 'input': 'full', 'requestId': 'fault-507'})
        self.assertEqual(status, 202, created)
        self.assertIn('id', created)

    def test_native_drain_counts_live_workflows(self):
        revision = self.request('GET', '/healthz', token=None)[1]['revision']['commit']
        self.assertIsNotNone(revision)
        status, workflow = self.request('POST', '/v1/workflows', {'steps': [
            {'id': 'slow-step', 'agentId': 'slow', 'input': 'work'}]})
        self.assertEqual(status, 202)
        body = {'transactionId': 'workflow-drain', 'revision': revision, 'requestId': 'one'}
        status, hold = self.request('POST', '/v1/admin/update/drain', body)
        self.assertEqual(status, 200)
        self.assertEqual(hold['workflows'], 1)
        self.assertFalse(hold['quiesced'])
        self.assertEqual(self.wait_workflow(workflow['id'])['status'], 'completed')
        params = {'transactionId': body['transactionId'], 'revision': revision,
                  'capability': hold['capability']}
        from urllib.parse import urlencode
        self.assertTrue(self.request('GET', '/v1/admin/update/drain?' + urlencode(params))[1]['quiesced'])
        self.assertEqual(self.request('DELETE', '/v1/admin/update/drain', params)[0], 200)

    def test_native_drain_refuses_unknown_or_foreign_revision(self):
        revision = self.request('GET', '/healthz', token=None)[1]['revision']['commit']
        if os.environ.get('RELAY_EXPECT_UNKNOWN_REVISION'):
            self.assertIsNone(revision)
        wrong = '0' * 40 if revision != '0' * 40 else '1' * 40
        status, body = self.request('POST', '/v1/admin/update/drain',
                                    {'transactionId': 'test', 'revision': wrong})
        self.assertEqual((status, body['error']), (409, 'revision_mismatch'))
        self.assertEqual(self.request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'open'})[0], 202)

    def test_update_refresh_does_not_wait_for_inflight_task_wait(self):
        import update_transaction as tx
        result = []
        thread = threading.Thread(target=lambda: result.append(self.request(
            'POST', '/v1/tasks', {'agentId': 'slow', 'input': 'slow', 'waitMs': 4000})))
        thread.start()
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            if self.request('GET', '/v1/status')[1]['active']:
                break
            time.sleep(.02)
        else:
            self.fail('task never became active')
        update_state = Path(self.tmp.name) / 'agent-relay'
        update_state.mkdir(mode=0o700)
        device = update_state / 'device-id'
        device.write_text('a' * 32)
        device.chmod(0o600)
        tx._write_journal(update_state, dict(schema=tx.TRANSACTION_SCHEMA,
                          transactionId='txn-test', phase='prepared', revision='b' * 40,
                          binding=tx.install_fingerprint(update_state), evidence=[]))
        status, state = self.request('POST', '/v1/admin/update/state')
        self.assertEqual(status, 200)
        self.assertTrue(state['admissionClosed'])
        self.assertTrue(thread.is_alive(), 'refresh must not wait for the task response')
        thread.join(timeout=5)
        self.assertFalse(thread.is_alive())
        self.assertEqual(result[0][0], 200)
        self.assertEqual(result[0][1]['status'], 'completed')

    def test_auto_resume_waits_for_update_barrier(self):
        import update_transaction as tx
        store, run_id, assignment, path, prior, tree = self._auto_resume_fixture('Update barrier')
        update_state = Path(self.tmp.name) / 'agent-relay'
        update_state.mkdir(mode=0o700)
        device = update_state / 'device-id'
        device.write_text('a' * 32)
        device.chmod(0o600)
        tx._write_journal(update_state, dict(schema=tx.TRANSACTION_SCHEMA,
                          transactionId='txn-test', phase='prepared', revision='b' * 40,
                          binding=tx.install_fingerprint(update_state), evidence=[]))
        self.start()
        self.assertEqual(len(store.list_attempts(run_id)), 1)
        self.assertEqual(store.list_attempts(run_id)[0]['status'], 'interrupted')
        self.assertFalse(any(event['kind'] == 'resumed' for event in store.get_run(run_id)['events']))
        self.assertEqual(self.request('POST', path + '/resume', {
            'assignmentId': assignment})[0], 503)

    def test_auto_resume_refuses_unverified_or_alive_writer(self):
        store, run_id, assignment, path, prior, tree = self._auto_resume_fixture('Unverified auto resume')
        native = Path(self.env['AGENT_RELAY_PREFERENCES_FILE']).with_name('preferences.native.json')
        native.write_text(json.dumps({'version': 1, 'policies': {'global': {
            'changes': {'recovery': {'mode': 'same_agent_retry', 'maxRetries': 3}},
            'expiresAt': None}}, 'proposals': []}))
        self.start()
        self.assertEqual(len(store.list_attempts(run_id)), 1)
        status, refused = self.request('POST', path + '/recovery', {
            'assignmentId': assignment, 'attemptId': prior, 'action': 'confirm_stop'})
        self.assertEqual(status, 409, refused)
        self.assertIn(refused['error'], ('recovery_writer_alive', 'recovery_stop_unverified'))
        self.assertEqual((tree / 'checkpoint').read_text(), 'checkpoint')

    def test_auto_resume_does_not_restart_unverified_native_attempt(self):
        store, run_id, assignment, path, prior, tree = self._auto_resume_fixture('Auto resume')
        native = Path(self.env['AGENT_RELAY_PREFERENCES_FILE']).with_name('preferences.native.json')
        native.write_text(json.dumps({'version': 1, 'policies': {'global': {
            'changes': {'recovery': {'mode': 'same_agent_retry', 'maxRetries': 3}},
            'expiresAt': None}}, 'proposals': []}))
        for _ in range(2):
            self.start()
            attempts = store.list_attempts(run_id)
            self.assertEqual(len(attempts), 1, attempts)
            self.assertEqual(attempts[0]['id'], prior)
            self.assertEqual(attempts[0]['status'], 'interrupted')
            self.assertEqual((tree / 'checkpoint').read_text(), 'checkpoint')
            self.stop()

    def test_auto_resume_permanent_block_is_recorded_once_across_restarts(self):
        store, run_id, assignment, path, prior, tree = self._auto_resume_fixture('Blocked auto resume')
        self.start()
        status, cancelled = self.request('POST', path + '/recovery', {
            'assignmentId': assignment, 'attemptId': prior, 'action': 'cancel'})
        self.assertEqual(status, 200, cancelled)
        self.stop()
        native = Path(self.env['AGENT_RELAY_PREFERENCES_FILE']).with_name('preferences.native.json')
        native.write_text(json.dumps({'version': 1, 'policies': {'global': {
            'changes': {'recovery': {'mode': 'same_agent_retry', 'maxRetries': 3}},
            'expiresAt': None}}, 'proposals': []}))
        self.start()
        self.assertEqual(len(store.list_attempts(run_id)), 1, store.list_attempts(run_id))
        self.assertEqual(store.get_run(run_id)['assignments'][0]['revision'], 1)
        status, refused = self.request('POST', path + '/recovery', {
            'assignmentId': assignment, 'attemptId': prior, 'action': 'continue_once'})
        self.assertEqual((status, refused['error']), (409, 'recovery_cancelled'))
        self.stop()
        self.start()
        self.assertEqual(len(store.list_attempts(run_id)), 1, store.list_attempts(run_id))
        status, refused = self.request('POST', path + '/recovery', {
            'assignmentId': assignment, 'attemptId': prior, 'action': 'continue_once'})
        self.assertEqual((status, refused['error']), (409, 'recovery_cancelled'))

    def test_auto_resume_stays_blocked_when_source_repository_returns(self):
        store, run_id, assignment, path, prior, tree = self._auto_resume_fixture('Unmounted source')
        native = Path(self.env['AGENT_RELAY_PREFERENCES_FILE']).with_name('preferences.native.json')
        native.write_text(json.dumps({'version': 1, 'policies': {'global': {
            'changes': {'recovery': {'mode': 'same_agent_retry', 'maxRetries': 3}},
            'expiresAt': None}}, 'proposals': []}))
        away = self.source_repo.with_name('source-repo-away')
        self.source_repo.rename(away)
        self.start()
        self.assertEqual(len(store.list_attempts(run_id)), 1)
        self.stop()
        away.rename(self.source_repo)
        self.start()
        self.assertEqual(len(store.list_attempts(run_id)), 1)
        status, refused = self.request('POST', path + '/recovery', {
            'assignmentId': assignment, 'attemptId': prior, 'action': 'confirm_stop'})
        self.assertEqual(status, 409, refused)
        self.assertIn(refused['error'], ('recovery_writer_alive', 'recovery_stop_unverified'))
        self.assertEqual((tree / 'checkpoint').read_text(), 'checkpoint')

    def test_auto_resume_skips_interrupted_non_native_attempt(self):
        store, run_id, assignment, path, prior, tree = self._auto_resume_fixture('Non-native auto resume')
        with sqlite3.connect(Path(self.tmp.name) / 'teams.sqlite3') as db:
            db.execute("UPDATE attempts SET status='interrupted' WHERE id=?", (prior,))
            db.execute('DELETE FROM native_attempt_owners WHERE attempt_id=?', (prior,))
        self.start()
        self.assertEqual(len(store.list_attempts(run_id)), 1)
        self.assertEqual(store.list_attempts(run_id)[0]['status'], 'interrupted')
        self.assertFalse(any(e['kind'] in ('resumed', 'resume_blocked')
                             for e in store.get_run(run_id)['events']))

    def test_native_team_attempt_survives_restart_and_replay(self):
        self.init_dispatch_repo()
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Restart dispatch', 'lead', [{'id': 'codex', 'agentId': 'slow-team-worker'}])
        run_id = run['id']
        assignment_id = store.assign(run_id, 'lead', 'codex', 'take a long time')
        store.set_phase(run_id, 'lead', 'specification', 'Approved', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        path = '/v1/teams/' + run_id
        body = {'assignmentId': assignment_id, 'requestId': 'restart-stable-request',
                'sourceRepo': str(self.source_repo), 'baseCommit': self.source_commit}
        status, dispatched = self.request('POST', path + '/dispatch', body)
        self.assertIn(status, (200, 202), dispatched)
        attempt_id = dispatched['attempt']['id']
        deadline = time.monotonic() + 5
        current = []
        while time.monotonic() < deadline:
            current = store.list_attempts(run_id)
            if current and current[0]['status'] == 'running':
                break
            time.sleep(.05)
        self.assertTrue(current, 'dispatch did not create an attempt')
        self.stop()
        self.start()

        status, attempts = self.request('GET', path + '/attempts')
        self.assertEqual(status, 200)
        matching = [item for item in attempts['attempts'] if item['id'] == attempt_id]
        self.assertEqual(len(matching), 1, attempts)
        self.assertEqual(matching[0]['status'], 'interrupted', matching[0])
        status, replay = self.request('POST', path + '/dispatch', body)
        self.assertEqual(status, 200, replay)
        self.assertEqual(replay['attempt']['id'], attempt_id)
        status, attempts = self.request('GET', path + '/attempts')
        self.assertEqual(status, 200)
        self.assertEqual([item['id'] for item in attempts['attempts']], [attempt_id])
        self.assertEqual(len(store.list_attempts(run_id)), 1)

    def test_owner_team_summary_artifact_question_and_conclusion(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Owner records', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        run_id = run['id']
        base = '/v1/teams/' + run_id
        self.assertEqual(self.request('POST', base + '/summary', {
            'summary': 'Current summary',
        })[0], 200)
        artifact_status, _ = self.request('POST', base + '/artifacts', {
            'kind': 'document', 'title': 'Design', 'uri': 'file:///design.md',
        })
        self.assertEqual(artifact_status, 200)
        question_status, _ = self.request('POST', base + '/questions', {
            'question': 'Which platform should we target?',
        })
        self.assertEqual(question_status, 200)
        view = store.main_view(run_id)
        question = next(item for item in view['questions'] if item['pending'])
        self.assertEqual(view['summary']['text'], 'Current summary')
        self.assertEqual(view['artifacts'][0]['title'], 'Design')
        self.assertEqual(question['body'], 'Which platform should we target?')

        answer_status, _ = self.request('POST', base + '/questions/' + question['id'], {
            'answer': 'Linux',
        })
        self.assertEqual(answer_status, 200)
        answered = store.main_view(run_id)
        self.assertFalse(any(item['pending'] for item in answered['questions']))
        self.assertTrue(any(event['kind'] == 'user_answer' and event['body'] == 'Linux'
                            for event in answered['events']))

        _, message = self.request('POST', base + '/messages', {
            'recipientId': 'codex', 'body': 'Please review the design',
        })
        thread_id = store.list_inbox(run_id, 'codex', unread_only=True)[0]['id']
        conclusion_status, _ = self.request('POST', base + '/conclusions', {
            'threadId': thread_id, 'summary': 'Design reviewed',
            'rationale': 'It meets the requirements', 'action': 'proceed',
        })
        self.assertEqual(conclusion_status, 200)
        conclusion = next(event for event in store.main_view(run_id)['events']
                          if event['kind'] == 'conclusion')
        self.assertEqual(conclusion['thread_id'], thread_id)
        self.assertEqual(json.loads(conclusion['body'])['summary'], 'Design reviewed')

    def test_owner_team_history_export_and_attempts(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('History export', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        run_id = run['id']
        store.set_phase(run_id, 'lead', 'specification', 'Persisted spec', approved=True)
        external = Path(self.tmp.name) / 'outside-history'
        external.mkdir()
        history_repo = Path(self.tmp.name) / 'team-history'
        history_repo.symlink_to(external, target_is_directory=True)
        status, rejected = self.request('POST', '/v1/teams/' + run_id + '/history', {})
        self.assertEqual(status, 500)
        self.assertEqual(rejected['error'], 'history_export_failed')
        self.assertEqual(list(external.iterdir()), [])

        history_repo.unlink()
        status, first = self.request('POST', '/v1/teams/' + run_id + '/history', {})
        self.assertEqual(status, 200, first)
        self.assertTrue(first['changed'])
        self.assertEqual(first['paths'], ['runs/' + run_id + '/run.json',
                                          'runs/' + run_id + '/specification.md'])
        exported = team_history._records(store.get_run(run_id))
        for relative, expected_bytes in exported.items():
            self.assertEqual((history_repo / relative).read_bytes(), expected_bytes)

        unrelated = history_repo / 'unrelated.txt'
        unrelated.write_text('must not be committed')
        subprocess.run(['git', '-C', str(history_repo), 'add', '--', 'unrelated.txt'], check=True)
        status, refused = self.request('POST', '/v1/teams/' + run_id + '/history', {})
        self.assertEqual(status, 500)
        self.assertEqual(refused['error'], 'history_export_failed')
        subprocess.run(['git', '-C', str(history_repo), 'reset', '--quiet', '--', 'unrelated.txt'], check=True)
        unrelated.unlink()

        status, second = self.request('POST', '/v1/teams/' + run_id + '/history', {})
        self.assertEqual(status, 200, second)
        self.assertFalse(second['changed'])
        self.assertEqual(second['commit'], first['commit'])

        status, attempts = self.request('GET', '/v1/teams/' + run_id + '/attempts')
        self.assertEqual(status, 200)
        self.assertEqual(attempts, {'attempts': store.main_view(run_id)['attempts']})

    def test_native_mcp_owner_team_create_assign_and_get(self):
        def call(name, arguments, env=None):
            request = {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call',
                       'params': {'name': name, 'arguments': arguments}}
            result = subprocess.run([str(BIN), 'mcp'], input=json.dumps(request) + '\n',
                                    text=True, capture_output=True, env=env or self.env,
                                    timeout=10, check=True)
            response = json.loads(result.stdout.splitlines()[0])
            self.assertNotIn('error', response, response)
            return response['result']

        created = call('create_team', {'objective': 'Via native MCP',
                                       'participants': [{'id': 'codex', 'agentId': 'echo'}]})
        payload = json.loads(created['content'][0]['text'])
        team_id = payload['team']['id']
        assigned = call('assign_team_work', {'teamId': team_id, 'participantId': 'codex',
                                             'assignment': 'MCP assignment'})
        assigned_payload = json.loads(assigned['content'][0]['text'])
        self.assertEqual(assigned_payload['team']['assignments'][0]['text'], 'MCP assignment')
        fetched = call('get_team', {'teamId': team_id})
        fetched_payload = json.loads(fetched['content'][0]['text'])
        self.assertEqual(fetched_payload['team']['id'], team_id)
        self.assertEqual(fetched_payload['team']['assignments'][0]['id'],
                         assigned_payload['team']['assignments'][0]['id'])

    def test_team_participant_credentials_scope_rotation_and_revocation(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Credential scope', 'lead', [
            {'id': 'codex', 'agentId': 'echo'}, {'id': 'hidden', 'agentId': 'echo'},
        ])
        other = store.create_run('Other team', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        run_id, other_id = run['id'], other['id']
        store.assign(run_id, 'lead', 'codex', 'Codex private assignment')
        store.assign(run_id, 'lead', 'hidden', 'Hidden private assignment')
        store.post_message(run_id, 'lead', 'hidden', 'Hidden private message')
        path = '/v1/teams/' + run_id
        status, minted = self.request('POST', path + '/credentials', {'participantId': 'codex'})
        self.assertEqual(status, 201, minted)
        old_token = minted['token']
        self.assertEqual(self.request('POST', path + '/checkpoint', {}, token=old_token)[0], 403)
        status, view = self.request('GET', path, token=old_token)
        self.assertEqual(status, 200)
        serialized = json.dumps(view)
        self.assertIn('Codex private assignment', serialized)
        self.assertNotIn('Hidden private assignment', serialized)
        self.assertNotIn('Hidden private message', serialized)
        self.assertEqual(self.request('GET', '/v1/teams', token=old_token)[0], 403)
        self.assertEqual(self.request('GET', '/v1/teams/' + other_id, token=old_token)[0], 403)

        status, rotated = self.request('POST', path + '/credentials', {'participantId': 'codex'})
        self.assertEqual(status, 201)
        new_token = rotated['token']
        self.assertNotEqual(old_token, new_token)
        self.assertIn(self.request('GET', path, token=old_token)[0], (401, 403))
        self.assertEqual(self.request('GET', path, token=new_token)[0], 200)

        self.assertEqual(self.request('POST', path + '/close', {'summary': 'Done'})[0], 200)
        self.assertEqual(self.request('POST', path + '/reopen', {'phase': 'review'})[0], 200)
        self.assertIn(self.request('GET', path, token=new_token)[0], (401, 403))

    def test_participant_inbox_ack_and_message_scope(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Participant routes', 'lead', [
            {'id': 'codex', 'agentId': 'echo'}, {'id': 'hidden', 'agentId': 'echo'},
        ])
        run_id = run['id']
        owner_path = '/v1/teams/' + run_id
        own_thread = store.post_message(run_id, 'lead', 'codex', 'Private to codex')
        other_thread = store.post_message(run_id, 'lead', 'hidden', 'Private to hidden')
        status, credential = self.request('POST', owner_path + '/credentials', {
            'participantId': 'codex',
        })
        self.assertEqual(status, 201)
        token = credential['token']
        status, inbox = self.request('GET', owner_path + '/inbox', token=token)
        self.assertEqual(status, 200)
        self.assertEqual([event['id'] for event in inbox['events']], [own_thread])
        self.assertNotIn('Private to hidden', json.dumps(inbox))

        status, ack = self.request('POST', owner_path + '/ack', {'eventId': own_thread}, token=token)
        self.assertEqual(status, 200)
        self.assertEqual(ack['eventId'], own_thread)
        self.assertEqual(self.request('POST', owner_path + '/ack', {'eventId': other_thread}, token=token)[0], 404)

        status, sent = self.request('POST', owner_path + '/messages', {
            'actor': 'hidden', 'recipientId': 'lead', 'body': 'Codex response',
            'threadId': own_thread,
        }, token=token)
        self.assertEqual(status, 200, sent)
        recorded = next(event for event in store.get_run(run_id)['events']
                        if event['body'] == 'Codex response')
        self.assertEqual(recorded['actor'], 'codex')
        self.assertEqual(recorded['thread_id'], own_thread)
        self.assertEqual(self.request('POST', owner_path + '/messages', {
            'recipientId': 'lead', 'body': 'Unauthorized private reply',
            'threadId': other_thread,
        }, token=token)[0], 403)
        scoped = self.request('GET', owner_path, token=token)[1]['team']
        self.assertNotIn('Private to hidden', json.dumps(scoped))
        self.assertNotIn('Unauthorized private reply', json.dumps(scoped))

    def test_participant_new_thread_requires_own_assignment(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Assignment scope', 'owner', [
            {'id': 'lead', 'agentId': 'echo'}, {'id': 'peer', 'agentId': 'echo'},
        ])
        run_id = run['id']
        own = store.assign(run_id, 'owner', 'lead', 'Own assignment')
        peer = store.assign(run_id, 'owner', 'peer', 'Peer secret assignment')
        store.post_message(run_id, 'owner', 'peer', 'Peer secret message')
        path = '/v1/teams/' + run_id
        status, credential = self.request('POST', path + '/credentials', {'participantId': 'lead'})
        self.assertEqual(status, 201)
        token = credential['token']
        body = {'recipientId': 'owner', 'body': 'New thread'}
        self.assertEqual(self.request('POST', path + '/messages', body, token=token)[0], 403)
        self.assertEqual(self.request('POST', path + '/messages', dict(body, assignmentId=peer), token=token)[0], 403)
        status, sent = self.request('POST', path + '/messages', dict(body, assignmentId=own), token=token)
        self.assertEqual(status, 200, sent)
        self.assertNotIn('Peer secret', json.dumps(sent))

    def test_native_mcp_participant_tool_and_token_scope(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        own = store.create_run('MCP participant', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        other = store.create_run('MCP other team', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        status, minted = self.request('POST', '/v1/teams/' + own['id'] + '/credentials', {
            'participantId': 'codex',
        })
        self.assertEqual(status, 201)
        participant_env = dict(self.env, AGENT_RELAY_TEAM_TOKEN=minted['token'],
                               AGENT_RELAY_TOKEN=TOKEN)
        requests = [
            {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/list'},
            {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call',
             'params': {'name': 'get_team', 'arguments': {'teamId': own['id']}}},
            {'jsonrpc': '2.0', 'id': 3, 'method': 'tools/call',
             'params': {'name': 'get_team', 'arguments': {'teamId': other['id']}}},
            {'jsonrpc': '2.0', 'id': 4, 'method': 'tools/call',
             'params': {'name': 'create_team', 'arguments': {
                 'objective': 'Forbidden owner call', 'participants': [{'id': 'codex'}]}}},
            {'jsonrpc': '2.0', 'id': 5, 'method': 'tools/call',
             'params': {'name': 'delegate', 'arguments': {'agentId': 'echo', 'input': 'forbidden task'}}},
        ]
        result = subprocess.run([str(BIN), 'mcp'], input=''.join(json.dumps(item) + '\n' for item in requests),
                                text=True, capture_output=True, env=participant_env, timeout=10, check=True)
        responses = {item['id']: item for item in map(json.loads, result.stdout.splitlines())}
        tools = responses[1]['result']['tools']
        self.assertEqual({tool['name'] for tool in tools}, {
            'get_team', 'get_team_inbox', 'get_team_requests', 'post_team_message',
            'ack_team_delivery',
        })
        self.assertNotIn('error', responses[2], responses[2])
        self.assertIn(own['id'], json.dumps(responses[2]))
        self.assertTrue(responses[3].get('error') or responses[3].get('result', {}).get('isError'), responses[3])
        self.assertTrue(responses[4].get('error') or responses[4].get('result', {}).get('isError'), responses[4])
        self.assertTrue(responses[5].get('error') or responses[5].get('result', {}).get('isError'), responses[5])

    def test_mcp_catalog_and_dispatch_permissions_by_caller_role(self):
        """#963: verify MCP tools/list and direct tools/call permissions per caller role.

        Expected access matrix (rust/relay/src/mcp.rs):
        - Owner (AGENT_RELAY_TOKEN only):
            Advertises core owner tools, team tools, owner_tools, artifact_tools, and task tools.
            Permitted calls succeed across all categories.
        - Team participant (AGENT_RELAY_TEAM_TOKEN set):
            Advertises ONLY the 5 participant team tools:
            get_team, get_team_inbox, get_team_requests, post_team_message, ack_team_delivery.
            Permitted calls work on own team; cross-team calls fail.
            Hidden tools (task tools, owner team tools, core owner tools, owner_tools,
            artifact_tools) fail direct tools/call with -32602 and zero side effects.
        - Task-scoped worker (AGENT_RELAY_WORKER_TOKEN + AGENT_RELAY_PARENT_TASK_ID set):
            Advertises ONLY the 11 task tools:
            list_agents, delegate, preview_task, get_task, list_tasks, wait_task,
            cancel_task, inspect_output, read_output_page, get_usage,
            get_delegation_policy.
            Permitted task calls succeed under the worker token.
            Hidden tools (all team tools, core owner tools, owner_tools, artifact_tools)
            fail direct tools/call with -32602 and zero side effects.
        """
        def mcp_batch(env, requests):
            done = subprocess.run(
                [str(BIN), 'mcp'],
                input=''.join(json.dumps(item) + '\n' for item in requests),
                text=True, capture_output=True, env=env, timeout=15, check=True,
            )
            return {item['id']: item for item in map(json.loads, done.stdout.splitlines())}

        def counts(team_id):
            return {
                'teams': len(self.request('GET', '/v1/teams')[1]['teams']),
                'tasks': len(self.request('GET', '/v1/tasks')[1]['tasks']),
                'sessions': len(self.request('GET', '/v1/sessions')[1]['sessions']),
                'workflows': len(self.request('GET', '/v1/workflows')[1]['workflows']),
                'events': len(self.request('GET', '/v1/teams/' + team_id)[1]['team']['events']),
                'closed': self.request('GET', '/v1/teams/' + team_id)[1]['team'].get('closed'),
            }

        # 1. Owner role: verify catalog and permitted calls across categories.
        owner_replies = mcp_batch(self.env, [
            {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/list'},
            {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call',
             'params': {'name': 'get_relay_status', 'arguments': {}}},
            {'jsonrpc': '2.0', 'id': 3, 'method': 'tools/call',
             'params': {'name': 'create_team', 'arguments': {
                 'objective': 'MCP role matrix own team',
                 'participants': [{'id': 'codex', 'agentId': 'echo'}],
             }}},
            {'jsonrpc': '2.0', 'id': 4, 'method': 'tools/call',
             'params': {'name': 'list_sessions', 'arguments': {}}},
            {'jsonrpc': '2.0', 'id': 5, 'method': 'tools/call',
             'params': {'name': 'list_agents', 'arguments': {}}},
        ])
        owner_tools = {t['name'] for t in owner_replies[1]['result']['tools']}
        for name in ('get_relay_status', 'run_workflow', 'create_team', 'close_team',
                     'get_team', 'post_team_message', 'list_sessions', 'create_session',
                     'publish_artifact', 'list_agents', 'delegate'):
            self.assertIn(name, owner_tools)
        for rid in (2, 3, 4, 5):
            self.assertNotIn('error', owner_replies[rid], owner_replies[rid])
            self.assertFalse(owner_replies[rid]['result'].get('isError'), owner_replies[rid])

        own_team = owner_replies[3]['result']['structuredContent']['team']
        own_id = own_team['id']
        own_lead = own_team['lead']
        status, assigned = self.request('POST', '/v1/teams/' + own_id + '/assignments', {
            'participantId': 'codex', 'assignment': 'Report status',
        })
        self.assertEqual(status, 200, assigned)
        own_assignment = assigned['team']['assignments'][0]['id']
        other_id = self.request('POST', '/v1/teams', {
            'objective': 'MCP role matrix other team',
            'participants': [{'id': 'codex', 'agentId': 'echo'}],
        })[1]['team']['id']

        # 2. Team participant role: mint real team credential; keep AGENT_RELAY_TOKEN set
        # to prove participant scope takes precedence over owner env.
        status, minted = self.request('POST', '/v1/teams/' + own_id + '/credentials', {
            'participantId': 'codex',
        })
        self.assertEqual(status, 201, minted)
        participant_env = dict(self.env, AGENT_RELAY_TEAM_TOKEN=minted['token'],
                               AGENT_RELAY_TOKEN=TOKEN)
        p_ok = mcp_batch(participant_env, [
            {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/list'},
            {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call',
             'params': {'name': 'get_team', 'arguments': {'teamId': own_id}}},
            {'jsonrpc': '2.0', 'id': 3, 'method': 'tools/call',
             'params': {'name': 'get_team_requests', 'arguments': {'teamId': own_id}}},
            {'jsonrpc': '2.0', 'id': 4, 'method': 'tools/call',
             'params': {'name': 'post_team_message', 'arguments': {
                 'teamId': own_id, 'recipientId': own_lead,
                 'assignmentId': own_assignment, 'body': 'participant update',
             }}},
            {'jsonrpc': '2.0', 'id': 5, 'method': 'tools/call',
             'params': {'name': 'get_team', 'arguments': {'teamId': other_id}}},
        ])
        expected_participant = {
            'get_team', 'get_team_inbox', 'get_team_requests',
            'post_team_message', 'ack_team_delivery',
        }
        self.assertEqual({t['name'] for t in p_ok[1]['result']['tools']}, expected_participant)
        for rid in (2, 3, 4):
            self.assertNotIn('error', p_ok[rid], p_ok[rid])
            self.assertFalse(p_ok[rid]['result'].get('isError'), p_ok[rid])
        self.assertTrue(p_ok[5].get('error') or p_ok[5]['result'].get('isError'), p_ok[5])

        before_p_denied = counts(own_id)
        p_denied = mcp_batch(participant_env, [
            {'jsonrpc': '2.0', 'id': 10, 'method': 'tools/call',
             'params': {'name': 'create_team', 'arguments': {
                 'objective': 'forbidden participant team', 'participants': [{'id': 'codex'}],
             }}},
            {'jsonrpc': '2.0', 'id': 11, 'method': 'tools/call',
             'params': {'name': 'close_team', 'arguments': {'teamId': own_id}}},
            {'jsonrpc': '2.0', 'id': 12, 'method': 'tools/call',
             'params': {'name': 'delegate', 'arguments': {'agentId': 'echo', 'input': 'forbidden'}}},
            {'jsonrpc': '2.0', 'id': 13, 'method': 'tools/call',
             'params': {'name': 'create_session', 'arguments': {'title': 'forbidden'}}},
            {'jsonrpc': '2.0', 'id': 14, 'method': 'tools/call',
             'params': {'name': 'run_workflow', 'arguments': {'spec': {
                 'steps': [{'id': 'a', 'agentId': 'echo', 'input': 'forbidden'}],
             }}}},
            {'jsonrpc': '2.0', 'id': 15, 'method': 'tools/call',
             'params': {'name': 'get_relay_status', 'arguments': {}}},
            {'jsonrpc': '2.0', 'id': 16, 'method': 'tools/call',
             'params': {'name': 'publish_artifact', 'arguments': {'html': '<p>no</p>', 'slug': 'no'}}},
        ])
        for rid in range(10, 17):
            self.assertEqual(p_denied[rid].get('error', {}).get('code'), -32602, p_denied[rid])
        self.assertEqual(counts(own_id), before_p_denied)

        # 3. Task-scoped worker role: capture a real worker credential from cancel-branch.
        self.env['AGENT_RELAY_MAX_ACTIVE'] = '4'
        self.stop()
        self.start()
        root = self.submit('cancel-branch', 'mcp role matrix worker')
        try:
            self._wait_for(lambda: self.branch_file.exists() and self.grandchild_token_file.exists(), 'worker fixture tree quiescent')
            branch = json.loads(self.branch_file.read_text())
            worker_env = dict(self.env, AGENT_RELAY_WORKER_TOKEN=branch['token'],
                              AGENT_RELAY_PARENT_TASK_ID=branch['parent'],
                              AGENT_RELAY_TOKEN=TOKEN)
            w_ok = mcp_batch(worker_env, [
                {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/list'},
                {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call',
                 'params': {'name': 'list_tasks', 'arguments': {}}},
                {'jsonrpc': '2.0', 'id': 3, 'method': 'tools/call',
                 'params': {'name': 'get_usage', 'arguments': {}}},
                {'jsonrpc': '2.0', 'id': 4, 'method': 'tools/call',
                 'params': {'name': 'delegate', 'arguments': {
                     'agentId': 'echo', 'input': 'worker allowed child', 'waitMs': 5000,
                 }}},
            ])
            expected_worker = {
                'list_agents', 'delegate', 'preview_task', 'get_task', 'list_tasks',
                'wait_task', 'cancel_task', 'inspect_output', 'read_output_page',
                'get_usage', 'get_delegation_policy',
            }
            self.assertEqual({t['name'] for t in w_ok[1]['result']['tools']}, expected_worker)
            for rid in (2, 3, 4):
                self.assertNotIn('error', w_ok[rid], w_ok[rid])
                self.assertFalse(w_ok[rid]['result'].get('isError'), w_ok[rid])

            before_w_denied = counts(own_id)
            w_denied = mcp_batch(worker_env, [
                {'jsonrpc': '2.0', 'id': 20, 'method': 'tools/call',
                 'params': {'name': 'create_team', 'arguments': {
                     'objective': 'forbidden worker team', 'participants': [{'id': 'codex'}],
                 }}},
                {'jsonrpc': '2.0', 'id': 21, 'method': 'tools/call',
                 'params': {'name': 'get_team', 'arguments': {'teamId': own_id}}},
                {'jsonrpc': '2.0', 'id': 22, 'method': 'tools/call',
                 'params': {'name': 'post_team_message', 'arguments': {
                     'teamId': own_id, 'recipientId': 'codex', 'body': 'forbidden worker msg',
                 }}},
                {'jsonrpc': '2.0', 'id': 23, 'method': 'tools/call',
                 'params': {'name': 'create_session', 'arguments': {'title': 'forbidden worker'}}},
                {'jsonrpc': '2.0', 'id': 24, 'method': 'tools/call',
                 'params': {'name': 'run_workflow', 'arguments': {'spec': {
                     'steps': [{'id': 'a', 'agentId': 'echo', 'input': 'forbidden'}],
                 }}}},
                {'jsonrpc': '2.0', 'id': 25, 'method': 'tools/call',
                 'params': {'name': 'get_relay_status', 'arguments': {}}},
                {'jsonrpc': '2.0', 'id': 26, 'method': 'tools/call',
                 'params': {'name': 'get_usage_summary', 'arguments': {}}},
                {'jsonrpc': '2.0', 'id': 27, 'method': 'tools/call',
                 'params': {'name': 'publish_artifact', 'arguments': {'html': '<p>no</p>', 'slug': 'no'}}},
            ])
            for rid in range(20, 28):
                self.assertEqual(w_denied[rid].get('error', {}).get('code'), -32602, w_denied[rid])
            self.assertEqual(counts(own_id), before_w_denied)
        finally:
            self.request('POST', '/v1/tasks/' + root['id'] + '/cancel')

    def test_cross_runtime_conversation_history(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        with patch.object(artifact_store, 'state_dir', return_value=Path(self.env['AGENT_ARTIFACTS_DIR'])):
            artifact_store.publish('<p>review</p>', slug='review')
            comment = artifact_store.add_comment('review', 'Artifact feedback', to=['codex'])
            reply = artifact_store.reply(comment['id'], 'New feedback', author='owner')
            run = store.create_run('Review', 'lead', [{'id': 'codex'}])
            store.post_message(run['id'], 'lead', 'codex', 'Team feedback')
            status, thread = self.request('GET', '/v1/history/conversations?threadId=' + comment['id'])
            self.assertEqual(status, 200, thread)
            self.assertEqual({m['id'] for m in thread['messages']}, {'artifact:review:' + comment['id'], 'artifact:review:' + reply['id']})
            first_page = self.request('GET', '/v1/history/conversations?limit=1')[1]
            from urllib.parse import quote
            second_page = self.request('GET', '/v1/history/conversations?limit=1&cursor=' + quote(first_page['nextCursor']))[1]
            self.assertNotEqual(first_page['messages'][0]['id'], second_page['messages'][0]['id'])

    def test_modern_mcp_skills_embedded_bytes(self):
        def request(ident, method, params=None):
            return {'jsonrpc': '2.0', 'id': ident, 'method': method,
                    'params': {**(params or {}), '_meta': {PREFIX + 'protocolVersion': VERSION,
                               PREFIX + 'clientCapabilities': {'extensions': {EXTENSION: {}}}}}}
        calls = [request(1, 'server/discover'), request(2, 'skills/list')]
        calls += [request(10 + i, 'resources/read', {'uri': URI_ROOT + path}) for i, path in enumerate(FILES)]
        proc = subprocess.run([str(BIN), 'mcp'], input=''.join(json.dumps(c) + '\n' for c in calls),
                              text=True, capture_output=True, env=dict(self.env, AGENT_RELAY_MCP_SKILLS='1'), timeout=10, check=True)
        output = {v['id']: v for v in map(json.loads, proc.stdout.splitlines())}
        self.assertEqual(output[1]['result']['supportedVersions'], [VERSION])
        manifest, = output[2]['result']['skills']
        for i, (path, item) in enumerate(zip(FILES, manifest['resources'])):
            raw = (ROOT / 'skills' / 'agent-relay' / path).read_bytes()
            content, = output[10 + i]['result']['contents']
            self.assertEqual(content['text'].encode(), raw)
            self.assertEqual(item['digest'], 'sha256:' + hashlib.sha256(raw).hexdigest())

    def test_pressure_reading_refuses_new_workflows_and_kill_is_owner_only(self):
        status, reading = self.request('GET', '/v1/pressure')
        self.assertEqual(status, 200)
        self.assertEqual(reading['verdict'], 'ok')
        self.assertEqual(reading['admitBelow'], 'critical')
        self.assertEqual(reading['guard']['stopsAt'], 'critical')
        self.assertEqual(self.request('GET', '/v1/pressure', token=None)[0], 401)
        self.assertEqual(self.request('GET', '/v1/pressure', token='wrong')[0], 403)
        spec = {'steps': [{'id': 'one', 'agentId': 'echo', 'input': 'ok'}]}
        self.stop()
        self.env['AGENT_RELAY_ADMIT_BELOW'] = 'ok'
        self.start()
        status, refused = self.request('POST', '/v1/workflows', spec)
        self.assertEqual(status, 503)
        self.assertEqual(refused['error'], 'device_pressure')
        self.assertEqual(refused['pressure']['admitBelow'], 'ok')
        status, killed = self.request('POST', '/v1/pressure/kill', {})
        self.assertEqual(status, 200)
        self.assertEqual(killed['killed'], [])
        self.assertIn('device_pressure: stopped on request', killed['reason'])

    def test_communication_registry_and_team_wake(self):
        agents = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        config = json.loads(agents.read_text())
        config['agents'].append({'id': 'silent', 'command': '/bin/echo', 'communication': 'none',
                                 'readOnly': {'args': ['--read-only']}})
        config['agents'].append({'id': 'bad-http', 'type': 'http', 'url': 'http://127.0.0.1:9/',
                                 'communication': 'poll'})
        agents.write_text(json.dumps(config))
        self.stop()
        self.proc = subprocess.Popen([str(BIN), 'serve'], env=self.env,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        self.proc.wait(timeout=5)
        self.assertNotEqual(self.proc.returncode, 0)
        self.proc.stderr.close()
        self.proc = None
        config['agents'] = [agent for agent in config['agents'] if agent['id'] != 'bad-http']
        agents.write_text(json.dumps(config))
        self.start()

        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Wake', 'lead', [{'id': 'codex', 'agentId': 'readonly-command'}])
        run_id = run['id']
        store.set_phase(run_id, 'lead', 'specification', 'Approved', approved=True)
        assignment = store.assign(run_id, 'lead', 'codex', 'inspect', purpose='research')
        status, dispatched = self.request('POST', '/v1/teams/' + run_id + '/dispatch', {
            'assignmentId': assignment, 'requestId': 'wake-initial'})
        self.assertIn(status, (200, 202), dispatched)
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            attempts = store.list_attempts(run_id)
            if attempts and attempts[0]['status'] in ('completed', 'failed', 'cancelled', 'timed_out'):
                break
            time.sleep(.05)
        self.assertEqual(attempts[0]['status'], 'completed', attempts)
        provenance = store.get_dispatch_provenance(run_id, assignment, 1)
        self.assertIsNotNone(provenance)
        self.assertGreater(provenance['after_seq'], 0)

        status, sent = self.request('POST', '/v1/teams/' + run_id + '/messages', {
            'recipientId': 'codex', 'body': 'Please look again', 'kind': 'question'})
        self.assertEqual(status, 200, sent)
        self.assertEqual(sent['wake'][0]['status'], 'dispatched', sent)
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            attempts = store.list_attempts(run_id)
            if len(attempts) == 2 and all(a['status'] in ('completed', 'failed', 'cancelled', 'timed_out') for a in attempts):
                break
            time.sleep(.05)
        self.assertEqual(len(attempts), 2)
        self.assertTrue(all(a['status'] == 'completed' for a in attempts), attempts)

        revision = self.request('GET', '/healthz', token=None)[1]['revision']['commit']
        drain = {'transactionId': 'wake-drain', 'revision': revision, 'requestId': 'hold'}
        status, hold = self.request('POST', '/v1/admin/update/drain', drain)
        self.assertEqual(status, 200, hold)
        status, sent = self.request('POST', '/v1/teams/' + run_id + '/messages', {
            'recipientId': 'codex', 'body': 'Review after the drain', 'kind': 'question'})
        self.assertEqual(status, 200, sent)
        self.assertEqual(sent['wake'][0]['reason'], 'drain_active', sent)
        time.sleep(2.5)  # Allow the periodic reconciler to run while admission is closed.
        self.assertEqual(len(store.list_attempts(run_id)), 2)
        release = {'transactionId': 'wake-drain', 'revision': revision,
                   'capability': hold['capability']}
        self.assertEqual(self.request('DELETE', '/v1/admin/update/drain', release)[0], 200)
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline and len(store.list_attempts(run_id)) < 3:
            time.sleep(.1)
        self.assertEqual(len(store.list_attempts(run_id)), 3)

        silent = store.create_run('Silent wake', 'lead', [{'id': 'codex', 'agentId': 'silent'}])
        silent_id = silent['id']
        store.set_phase(silent_id, 'lead', 'specification', 'Approved', approved=True)
        silent_assignment = store.assign(silent_id, 'lead', 'codex', 'inspect', purpose='research')
        status, dispatched = self.request('POST', '/v1/teams/' + silent_id + '/dispatch', {
            'assignmentId': silent_assignment, 'requestId': 'silent-initial'})
        self.assertIn(status, (200, 202), dispatched)
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            attempts = store.list_attempts(silent_id)
            if attempts and attempts[0]['status'] in ('completed', 'failed', 'cancelled', 'timed_out'):
                break
            time.sleep(.05)
        status, sent = self.request('POST', '/v1/teams/' + silent_id + '/messages', {
            'recipientId': 'codex', 'body': 'Need a person', 'kind': 'question'})
        self.assertEqual(status, 200, sent)
        self.assertEqual(sent['wake'][0]['reason'], 'communication_none', sent)
        self.assertEqual(len(store.list_attempts(silent_id)), 1)
        blocked = [event for event in store.get_run(silent_id)['events'] if event['kind'] == 'wake_blocked']
        self.assertEqual(len(blocked), 1)

        store.post_message(run_id, 'lead', 'codex', 'Reconcile this follow-up', kind='question')
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline and len(store.list_attempts(run_id)) < 4:
            time.sleep(.1)
        self.assertEqual(len(store.list_attempts(run_id)), 4)

    def test_pressure_guard_stops_a_running_workflow_after_the_hold(self):
        stubs = Path(self.tmp.name) / 'pressure'
        stubs.mkdir()
        (stubs / 'level').write_text('0')
        (stubs / 'free').write_text('60')
        (stubs / 'swap').write_text('total = 2048.00M  used = 100.00M  free = 1948.00M')
        sysctl = stubs / 'sysctl'
        sysctl.write_text(
            '#!/bin/sh\n'
            'case "$2" in\n'
            '  vm.memory_pressure) cat "' + str(stubs / 'level') + '" ;;\n'
            '  kern.memorystatus_level) cat "' + str(stubs / 'free') + '" ;;\n'
            '  vm.swapusage) cat "' + str(stubs / 'swap') + '" ;;\n'
            '  *) exit 1 ;;\n'
            'esac\n')
        sysctl.chmod(0o755)
        self.stop()
        self.env.update({
            'AGENT_RELAY_SYSCTL': str(sysctl),
            'AGENT_RELAY_PRESSURE_INTERVAL_MS': '100',
            'AGENT_RELAY_PRESSURE_HOLD_MS': '400',
        })
        self.start()
        status, submitted = self.request('POST', '/v1/workflows', {
            'steps': [{'id': 'wait', 'agentId': 'slow', 'input': 'long job'}]})
        self.assertIn(status, (200, 202), submitted)
        workflow_id = submitted['id']
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            _, view = self.request('GET', '/v1/workflows/' + workflow_id)
            if view.get('status') == 'running':
                break
            time.sleep(.05)
        (stubs / 'level').write_text('2')
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            _, stopped = self.request('GET', '/v1/workflows/' + workflow_id)
            if stopped.get('status') == 'cancelled':
                break
            time.sleep(.05)
        self.assertEqual(stopped['status'], 'cancelled', stopped)
        self.assertTrue(stopped['error'].startswith('device_pressure: '), stopped)
        self.assertIn('the kernel reports critical memory pressure', stopped['error'])

    def test_mcp_delegate(self):
        request = {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call',
                   'params': {'name': 'delegate', 'arguments': {'agentId': 'echo', 'input': 'mcp echo', 'waitMs': 5000}}}
        result = subprocess.run([str(BIN), 'mcp'], input=json.dumps(request) + '\n',
                                text=True, capture_output=True, env=self.env, timeout=10, check=True)
        response = json.loads(result.stdout.splitlines()[0])
        self.assertNotIn('error', response)
        self.assertIn('mcp echo', json.dumps(response))

    # --- #945 owner shared requests ---
    def _shared_count(self):
        db_path = Path(self.tmp.name) / 'teams.sqlite3'
        with sqlite3.connect(db_path) as db:
            exists = db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='shared_requests'").fetchone()
            return db.execute('SELECT COUNT(*) FROM shared_requests').fetchone()[0] if exists else 0

    def _mint(self, run_id, participant):
        status, minted = self.request('POST', '/v1/teams/' + run_id + '/credentials', {'participantId': participant})
        self.assertEqual(status, 201, minted)
        return minted['token']

    def test_shared_request_unicode_round_trip_and_revision(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run_id = store.create_run('Shared request', 'lead', [{'id': 'codex', 'agentId': 'echo'}])['id']
        base = '/v1/teams/' + run_id + '/shared-requests'
        text = '  leading emoji \U0001F680 combining e\u0301 RTL \u0645\u0631\u062D\u0628\u0627\t tabbed\nsecond line trailing  \n'
        status, created = self.request('POST', base, {'text': text})
        self.assertEqual(status, 201, created)
        self.assertNotIn(text.strip(), json.dumps(created))
        self.assertEqual(created['revision'], 1)
        self.assertTrue(created['reference'].endswith('/shared-requests/' + created['id']))
        status, got = self.request('GET', base + '/' + created['id'])
        self.assertEqual(status, 200, got)
        self.assertEqual(got['author'], 'owner')
        self.assertEqual(got['authorKind'], 'owner')
        self.assertEqual(got['currentRevision']['text'], text)
        self.assertEqual(got['revisions'][0]['text'], text)
        revised = ' corrected\nwording '
        status, rev = self.request('POST', base + '/' + created['id'] + '/revisions', {'text': revised})
        self.assertEqual(status, 201, rev)
        self.assertEqual(rev['revision'], 2)
        self.assertEqual(rev['previousRevisionId'], created['revisionId'])
        self.assertNotIn(revised.strip(), json.dumps(rev))
        status, got = self.request('GET', base + '/' + created['id'])
        self.assertEqual([r['text'] for r in got['revisions']], [text, revised])
        self.assertEqual(got['revisions'][1]['previousRevisionId'], created['revisionId'])
        self.assertEqual(got['currentRevision']['revision'], 2)
        self.assertEqual(got['currentRevision']['text'], revised)
        status, lst = self.request('GET', base + '/' + created['id'] + '/revisions')
        self.assertEqual(status, 200)
        self.assertEqual([r['text'] for r in lst['revisions']], [text, revised])
        # artifact/event surface the compact reference, never the text
        with sqlite3.connect(Path(self.tmp.name) / 'teams.sqlite3') as db:
            arts = db.execute("SELECT actor,kind,uri FROM artifacts WHERE run_id=?", (run_id,)).fetchall()
            ev_bodies = [r[0] for r in db.execute("SELECT body FROM events WHERE run_id=? AND kind='artifact'", (run_id,))]
        self.assertTrue(any(a[0] == 'owner' and a[1] == 'owner_request' and a[2] == created['reference'] for a in arts), arts)
        self.assertTrue(ev_bodies and all(text not in b and revised not in b for b in ev_bodies), ev_bodies)
        for bad in ({}, {'text': ''}, {'text': 3}, {'author': 'codex', 'text': 'x'}, {'actor': 'owner', 'text': 'x'}, {'authorKind': 'owner', 'text': 'x'}, {'runId': run_id, 'text': 'x'}, {'messages': ['x'], 'text': 'x'}):
            self.assertEqual(self.request('POST', base, bad)[0], 400, bad)
        self.assertEqual(self._shared_count(), 1)

    def test_shared_request_participant_refused_and_no_auto_publish(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run_id = store.create_run('No auto publish', 'lead', [{'id': 'codex', 'agentId': 'echo'}])['id']
        base = '/v1/teams/' + run_id + '/shared-requests'
        self.assertEqual(self._shared_count(), 0)
        status, _ = self.request('POST', '/v1/teams/' + run_id + '/messages', {'recipientId': 'codex', 'body': 'ordinary message'})
        self.assertEqual(status, 200)
        self.assertEqual(self._shared_count(), 0)
        codex = self._mint(run_id, 'codex')
        self.assertEqual(self.request('POST', base, {'text': 'forged owner text'}, token=codex)[0], 403)
        status, created = self.request('POST', base, {'text': 'owner original'})
        self.assertEqual(status, 201, created)
        self.assertEqual(self.request('POST', base + '/' + created['id'] + '/revisions', {'text': 'forged revision'}, token=codex)[0], 403)
        self.assertEqual(self.request('POST', base + '/' + created['id'] + '/revisions', {'text': 'x', 'author': 'codex'})[0], 400)
        # participant read of same run allowed
        status, got = self.request('GET', base + '/' + created['id'], token=codex)
        self.assertEqual(status, 200, got)
        self.assertEqual(got['currentRevision']['text'], 'owner original')
        status, view = self.request('GET', '/v1/teams/' + run_id, token=codex)
        self.assertEqual(status, 200, view)
        self.assertTrue(any(a.get('uri') == got['reference'] for a in view['team']['artifacts']), view)
        # agent quoting owner text stays an agent-attributed message, no new shared row
        assignment_id = store.assign(run_id, 'lead', 'codex', 'Quote fixture')
        status, sent = self.request('POST', '/v1/teams/' + run_id + '/messages', {'recipientId': 'lead', 'body': 'owner original', 'assignmentId': assignment_id}, token=codex)
        self.assertEqual(status, 200, sent)
        quoted = [e for e in sent['team']['events'] if e['body'] == 'owner original']
        self.assertTrue(quoted and all(e['actor'] == 'codex' for e in quoted), sent)
        self.assertEqual(self._shared_count(), 1)

    def test_shared_request_cross_run_and_closed(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run_a = store.create_run('Run A', 'lead', [{'id': 'codex', 'agentId': 'echo'}])['id']
        run_b = store.create_run('Run B', 'lead', [{'id': 'codex', 'agentId': 'echo'}])['id']
        base_a = '/v1/teams/' + run_a + '/shared-requests'
        base_b = '/v1/teams/' + run_b + '/shared-requests'
        status, created = self.request('POST', base_a, {'text': 'run A text'})
        self.assertEqual(status, 201, created)
        rid = created['id']
        self.assertEqual(self.request('GET', base_b + '/' + rid)[0], 404)
        self.assertEqual(self.request('POST', base_b + '/' + rid + '/revisions', {'text': 'cross'})[0], 404)
        token_b = self._mint(run_b, 'codex')
        self.assertEqual(self.request('GET', base_a + '/' + rid, token=token_b)[0], 403)
        self.assertEqual(self.request('POST', '/v1/teams/no-such-run/shared-requests', {'text': 'x'})[0], 404)
        self.assertEqual(self.request('GET', base_a + '/missing')[0], 404)
        self.assertEqual(self.request('POST', '/v1/teams/' + run_a + '/close', {'summary': 'Done'})[0], 200)
        self.assertEqual(self.request('POST', base_a, {'text': 'too late'})[0], 409)
        self.assertEqual(self.request('POST', base_a + '/' + rid + '/revisions', {'text': 'too late'})[0], 409)
        status, got = self.request('GET', base_a + '/' + rid)
        self.assertEqual(status, 200, got)
        self.assertEqual(got['currentRevision']['text'], 'run A text')


LEGACY_SECRET = 'synthetic-legacy-token-D1-702-marker'
LEGACY_DEFAULT = {'profile': 'medium', 'mode': 'balanced', 'concurrency': 3,
                  'maxTasks': 6, 'maxDepth': 1, 'timeoutMs': 900000,
                  'retries': 1, 'reviewers': 1,
                  'checkpointIntervalSeconds': 900,
                  'checkpointIntervalMinutes': 15,
                  'routing': {'light': None, 'scoped': None, 'review': None}}
# Native-only fields (docs/delegation-preferences.md): the Python relay has
# no notify, snapshot or recovery policy, so Rust effective() adds them.
RUST_LEGACY_DEFAULT = dict(LEGACY_DEFAULT, notificationMode='automatic',
                           worktreeSnapshots=False,
                           recovery={'mode': 'ask', 'maxRetries': 1,
                                     'fallbackAgents': []})
LEGACY_WORKER = '''import json, os, sys, time
json.load(sys.stdin)
with open(os.environ["RESULT_FILE"], "w") as f:
    json.dump({"token": os.environ.get("AGENT_RELAY_WORKER_TOKEN", ""),
               "parent": os.environ.get("AGENT_RELAY_PARENT_TASK_ID", "")}, f)
time.sleep(30)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": "held"}))
'''


class LegacyHomeParity(unittest.TestCase):
    """#702: a disposable legacy home behaves the same in Python and Rust.

    Every case uses a synthetic home under a temp dir and loopback only.
    The synthetic token value must never appear in output or responses.
    Known divergences are asserted as observed: malformed preferences fail
    Rust startup but only fail Python requests, and Python has no token
    uid check (mode plus readability only).
    """

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        # Resolve the /var symlink on macOS: the Rust sqlite open uses NOFOLLOW.
        self.home = Path(self.tmp.name).resolve()
        self.cfg = self.home / '.config' / 'agent-relay'
        self.cfg.mkdir(parents=True)
        self.worker_script = self.home / 'capture-worker.py'
        self.worker_script.write_text(LEGACY_WORKER)
        self.worker_result = self.home / 'worker-result.json'
        self.write_registry()
        self.write_token()
        self._starts = 0
        self._procs = []
        self._output_handles = []
        self.addCleanup(self._stop_all)

    def write_registry(self):
        (self.cfg / 'agents.json').write_text(json.dumps({'agents': [
            {'id': 'lead', 'type': 'stdio', 'command': sys.executable,
             'args': [str(self.worker_script)], 'delegateTo': ['echo'],
             'env': {'RESULT_FILE': str(self.worker_result)}},
            {'id': 'echo', 'command': '/bin/echo'}]}))

    def write_token(self, value=LEGACY_SECRET, mode=0o600, kind='file'):
        token = self.cfg / 'token'
        if token.is_symlink() or token.is_file():
            token.unlink()
        elif token.is_dir():
            token.rmdir()
        real = self.cfg / 'real-token'
        if real.exists() or real.is_symlink():
            real.unlink()
        if kind == 'file':
            token.write_text(value + '\n' if value else '')
            token.chmod(mode)
        elif kind == 'symlink':
            real.write_text(value + '\n')
            real.chmod(0o600)
            token.symlink_to(real)
        elif kind == 'dir':
            token.mkdir()
            token.chmod(mode)
        return token

    def base_env(self):
        env = {k: v for k, v in os.environ.items()
               if not k.startswith(('AGENT_RELAY_', 'A2A_'))}
        env.update(HOME=str(self.home),
                   AGENT_RELAY_TOKEN_FILE=str(self.cfg / 'token'),
                   AGENT_RELAY_AGENTS_FILE=str(self.cfg / 'agents.json'),
                   AGENT_RELAY_PREFERENCES_FILE=str(self.cfg / 'delegation.json'),
                   PYTHONPATH=str(ROOT / 'src'), AGENT_RELAY_PRESSURE_GUARD='0')
        return env

    def start(self, kind):
        self._starts += 1
        label = '%s-%d' % (kind, self._starts)
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        out_path = self.home / (label + '.out')
        err_path = self.home / (label + '.err')
        out_handle, err_handle = open(out_path, 'w'), open(err_path, 'w')
        env = dict(self.base_env(), AGENT_RELAY_PORT=str(port), A2A_RELAY_PORT=str(port),
                   AGENT_RELAY_STATE_DIR=str(self.home / ('state-' + label)))
        cmd = [str(BIN), 'serve'] if kind == 'rust' else [sys.executable, str(ROOT / 'src' / 'server.py')]
        proc = subprocess.Popen(cmd, env=env, stdout=out_handle, stderr=err_handle, cwd=str(ROOT))
        self._procs.append(proc)
        self._output_handles.extend((out_handle, err_handle))
        handle = {'kind': kind, 'proc': proc, 'port': port, 'out': out_path,
                  'err': err_path, 'handles': (out_handle, err_handle), 'started': False}
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                return handle
            status, _ = self.request(port, 'GET', '/healthz', token=None)
            if status == 200:
                handle['started'] = True
                return handle
            time.sleep(.05)
        self.stop(handle)
        return handle

    def stop(self, handle):
        proc = handle['proc']
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()

    def _stop_all(self):
        for proc in self._procs:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
        for stream in self._output_handles:
            try:
                stream.close()
            except OSError:
                pass

    def output(self, handle):
        self.stop(handle)
        for stream in handle['handles']:
            try:
                stream.close()
            except OSError:
                pass
        return handle['err'].read_text(errors='replace') + handle['out'].read_text(errors='replace')

    def assert_no_secret(self, text, extra=()):
        self.assertNotIn(LEGACY_SECRET, text)
        for value in extra:
            if value:
                self.assertNotIn(value, text)

    def request(self, port, method, path, body=None, token=LEGACY_SECRET):
        headers = {'Content-Type': 'application/json'}
        if token is not None:
            headers['Authorization'] = 'Bearer ' + token
        req = urllib.request.Request('http://127.0.0.1:%d%s' % (port, path),
                                     data=None if body is None else json.dumps(body).encode(),
                                     headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=5) as response:
                return response.status, json.loads(response.read() or b'null')
        except urllib.error.HTTPError as exc:
            raw = exc.read()
            return exc.code, json.loads(raw or b'null')
        except (OSError, urllib.error.URLError):
            return None, None

    def python_prefs(self, script):
        return subprocess.run([sys.executable, '-c', script], env=self.base_env(),
                              capture_output=True, text=True, timeout=15)

    def python_effective(self):
        proc = self.python_prefs('import delegation_preferences as p, json; '
                                  'print(json.dumps(p.effective(), sort_keys=True))')
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    def rust_effective(self):
        proc = subprocess.run([str(BIN), 'preferences'], env=self.base_env(),
                              capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    def test_defaults_match_both_runtimes_and_servers_load_legacy_home(self):
        self.assertEqual(self.python_effective(), LEGACY_DEFAULT)
        self.assertEqual(self.rust_effective(), RUST_LEGACY_DEFAULT)
        for kind in ('python', 'rust'):
            with self.subTest(kind=kind):
                handle = self.start(kind)
                self.assertTrue(handle['started'])
                status, body = self.request(handle['port'], 'GET', '/v1/agents')
                self.assertEqual(status, 200, body)
                self.assertIn('echo', [a['id'] for a in body['agents']])
                for bad_token in (None, 'wrong-token'):
                    status, refused = self.request(handle['port'], 'GET', '/v1/agents', token=bad_token)
                    self.assertEqual(status, 401, refused)
                    self.assert_no_secret(json.dumps(refused))
                self.assert_no_secret(self.output(handle))

    def test_explicit_override_survives_restart_in_both_runtimes(self):
        (self.cfg / 'delegation.json').write_text(json.dumps({
            'version': 1, 'revision': 3, 'history': [], 'proposals': [],
            'policies': {'global': {'expiresAt': None, 'changes': {
                'concurrency': 2, 'timeoutMs': 12345, 'routing': {'light': 'echo'}}}}}))
        expected = dict(LEGACY_DEFAULT, concurrency=2, timeoutMs=12345,
                        routing={'light': 'echo', 'scoped': None, 'review': None})
        self.assertEqual(self.python_effective(), expected)
        self.assertEqual(self.rust_effective(),
                         dict(RUST_LEGACY_DEFAULT, **{
                             k: expected[k] for k in ('concurrency', 'timeoutMs', 'routing')}))
        for kind in ('python', 'rust'):
            with self.subTest(restart_kind=kind):
                handle = self.start(kind)
                self.assertTrue(handle['started'])
                status, body = self.request(handle['port'], 'GET', '/v1/delegation/policy')
                self.assertEqual(status, 200, body)
                self.assertEqual(body['policy']['concurrency'], 2)
                self.assertEqual(body['policy']['timeoutMs'], 12345)
                self.assertEqual(body['policy']['routing']['light'], 'echo')
                self.assert_no_secret(json.dumps(body))
                self.assert_no_secret(self.output(handle))
        # Python rewrites the file; fresh Rust and Python readers see it.
        proc = self.python_prefs("import delegation_preferences as p; "
                                  "p.set_policy({'concurrency': 4})")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.python_effective()['concurrency'], 4)
        self.assertEqual(self.rust_effective()['concurrency'], 4)
        # Rust records a proposal; Python approves it; both readers see it.
        handle = self.start('rust')
        self.assertTrue(handle['started'])
        status, proposal = self.request(handle['port'], 'POST', '/v1/delegation/proposals',
                                         {'changes': {'timeoutMs': 23456}, 'reason': 'parity test'})
        self.assertEqual(status, 201, proposal)
        self.assert_no_secret(self.output(handle))
        proc = self.python_prefs('import delegation_preferences as p; p.approve(%r)' % proposal['id'])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.rust_effective()['timeoutMs'], 23456)
        self.assertEqual(self.python_effective()['timeoutMs'], 23456)
        handle = self.start('python')
        self.assertTrue(handle['started'])
        status, body = self.request(handle['port'], 'GET', '/v1/delegation/policy')
        self.assertEqual((status, body['policy']['timeoutMs']), (200, 23456), body)
        self.assert_no_secret(self.output(handle))

    @unittest.skipUnless(os.name == 'posix', 'file modes are POSIX-only')
    def test_token_permission_matrix_both_runtimes(self):
        cases = [
            ('0600 owned token', dict(mode=0o600), True, None),
            ('0644 world-readable', dict(mode=0o644), False,
             {'python': 'accessible to other users', 'rust': 'unsafe relay token file'}),
            ('0640 group-readable', dict(mode=0o640), False,
             {'python': 'accessible to other users', 'rust': 'unsafe relay token file'}),
            ('symlink to 0600 token', dict(kind='symlink'), False,
             {'python': 'is a symlink', 'rust': 'relay token unavailable'}),
            ('directory token path', dict(kind='dir', mode=0o700), False,
             {'python': 'cannot load the API token', 'rust': 'unsafe relay token file'}),
            ('empty token file', dict(value=''), False,
             {'python': 'is empty', 'rust': 'is empty'}),
        ]
        for label, kwargs, accepted, errors in cases:
            for kind in ('python', 'rust'):
                with self.subTest(case=label, kind=kind):
                    self.write_token(**kwargs)
                    handle = self.start(kind)
                    if accepted:
                        self.assertTrue(handle['started'])
                        status, body = self.request(handle['port'], 'GET', '/v1/agents')
                        self.assertEqual(status, 200, body)
                        self.assert_no_secret(json.dumps(body))
                        self.assert_no_secret(self.output(handle))
                    else:
                        self.assertFalse(handle['started'])
                        self.assertNotEqual(handle['proc'].poll(), None)
                        text = self.output(handle)
                        self.assertIn(errors[kind], text)
                        self.assert_no_secret(text)

    @unittest.skipUnless(os.name == 'posix', 'file ownership is POSIX-only')
    def test_wrong_owner_token_refused(self):
        # Constructing a readable other-owned 0600 file needs root. Without
        # it, an other-owned world-readable system file still exercises the
        # Rust uid check, and both loaders refuse the file.
        token = self.write_token()
        try:
            os.chown(token, 65534 if os.geteuid() != 65534 else 0, -1)
            token_path = str(token)
        except PermissionError:
            candidate = next((p for p in ('/etc/hosts', '/etc/passwd')
                              if os.path.exists(p) and os.stat(p).st_uid != os.geteuid()), None)
            if candidate is None:
                self.skipTest('cannot construct an other-owned token without root')
            token_path = candidate
        for kind in ('python', 'rust'):
            with self.subTest(kind=kind):
                if kind == 'python' and os.geteuid() == 0 and token_path == str(token):
                    continue  # root can read any 0600 file; Python has no uid check
                handle = self.start(kind) if token_path == str(token) else None
                if handle is None:
                    # Restart with the system file as the token file.
                    with socket.socket() as sock:
                        sock.bind(('127.0.0.1', 0))
                        free_port = sock.getsockname()[1]
                    proc_env = dict(self.base_env(), AGENT_RELAY_TOKEN_FILE=token_path,
                                    AGENT_RELAY_PORT=str(free_port), A2A_RELAY_PORT=str(free_port),
                                    AGENT_RELAY_STATE_DIR=str(self.home / ('state-wrong-owner-' + kind)))
                    proc = subprocess.run(
                        [str(BIN), 'serve'] if kind == 'rust'
                        else [sys.executable, str(ROOT / 'src' / 'server.py')],
                        env=proc_env, capture_output=True, text=True, timeout=15)
                    self.assertNotEqual(proc.returncode, 0)
                    self.assert_no_secret(proc.stdout + proc.stderr)
                    continue
                self.assertFalse(handle['started'])
                self.assert_no_secret(self.output(handle))

    def test_worker_context_refused_owner_routes_both_runtimes(self):
        owner_routes = [('GET', '/v1/delegation/history', None),
                        ('POST', '/v1/inbox/peek', {'recipient': 'owner'}),
                        ('GET', '/v1/sessions', None), ('GET', '/v1/workflows', None),
                        ('GET', '/v1/status', None)]
        for kind in ('python', 'rust'):
            with self.subTest(kind=kind):
                if self.worker_result.exists():
                    self.worker_result.unlink()
                handle = self.start(kind)
                self.assertTrue(handle['started'])
                status, task = self.request(handle['port'], 'POST', '/v1/tasks',
                                             {'agentId': 'lead', 'input': 'hold'})
                self.assertEqual(status, 202, task)
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline and not self.worker_result.exists():
                    time.sleep(.05)
                self.assertTrue(self.worker_result.exists(), 'worker credential not captured')
                info = json.loads(self.worker_result.read_text())
                self.assertTrue(info['token'] and info['parent'])
                bodies = []
                for method, path, body in owner_routes:
                    worker_status, worker_body = self.request(
                        handle['port'], method, path, body, token=info['token'])
                    owner_status, owner_body = self.request(handle['port'], method, path, body)
                    self.assertEqual(worker_status, 403, (method, path, worker_body))
                    self.assertEqual(owner_status, 200, (method, path, owner_body))
                    bodies.append((worker_body, owner_body))
                worker_status, _ = self.request(handle['port'], 'GET', '/v1/history/tasks',
                                                 token=info['token'])
                self.assertEqual(worker_status, 403)
                policy_status, policy_body = self.request(
                    handle['port'], 'GET', '/v1/delegation/policy?taskId=' + info['parent'],
                    token=info['token'])
                self.assertEqual(policy_status, 200, policy_body)
                bodies.append(policy_body)
                self.assert_no_secret(json.dumps(bodies), (info['token'],))
                self.request(handle['port'], 'DELETE', '/v1/tasks/' + info['parent'])
                self.assert_no_secret(self.output(handle), (info['token'],))

    def test_malformed_registry_refused_both_runtimes(self):
        cases = [('broken json', '{broken', None),
                 ('agents not an array', '{"agents": {}}', 'config.agents must be an array')]
        for label, content, needle in cases:
            (self.cfg / 'agents.json').write_text(content)
            for kind in ('python', 'rust'):
                with self.subTest(case=label, kind=kind):
                    handle = self.start(kind)
                    self.assertFalse(handle['started'])
                    text = self.output(handle)
                    self.assert_no_secret(text)
                    if needle:
                        self.assertIn(needle, text)
                    elif kind == 'python':
                        self.assertIn('Configuration error', text)
                    else:
                        self.assertIn('error:', text)
        self.write_registry()

    def test_malformed_preferences_refused_both_runtimes(self):
        cases = [('broken json', '{broken', 'invalid delegation preferences file'),
                 ('wrong version', json.dumps({'version': 2, 'revision': 0, 'policies': {},
                                                'history': [], 'proposals': []}),
                  'invalid delegation preferences file'),
                 ('unknown preference', json.dumps({'version': 1, 'revision': 0, 'history': [],
                                                     'proposals': [], 'policies': {'global': {
                                                         'expiresAt': None,
                                                         'changes': {'bogus': 1}}}}),
                  'unknown preference: bogus')]
        for label, content, needle in cases:
            (self.cfg / 'delegation.json').write_text(content)
            with self.subTest(case=label):
                py = self.python_prefs('import delegation_preferences as p; p.effective()')
                self.assertNotEqual(py.returncode, 0)
                self.assertIn(needle, py.stderr)
                self.assert_no_secret(py.stdout + py.stderr)
                rs = subprocess.run([str(BIN), 'preferences'], env=self.base_env(),
                                    capture_output=True, text=True, timeout=15)
                self.assertNotEqual(rs.returncode, 0)
                self.assertIn(needle, rs.stderr)
                self.assert_no_secret(rs.stdout + rs.stderr)
                rust = self.start('rust')
                self.assertFalse(rust['started'])
                rust_text = self.output(rust)
                self.assertIn(needle, rust_text)
                self.assert_no_secret(rust_text)
                python = self.start('python')
                self.assertTrue(python['started'])
                status, body = self.request(python['port'], 'GET', '/v1/delegation/policy')
                self.assertEqual(status, 400, body)
                self.assertIn(needle, json.dumps(body))
                self.assert_no_secret(json.dumps(body))
                self.assert_no_secret(self.output(python))
            (self.cfg / 'delegation.json').unlink()


class SymlinkedStateFolder(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        (self.root / 'agents.json').write_text(json.dumps({'agents': [{'id': 'echo', 'command': '/bin/echo'}]}))
        self.real = self.root / 'real'
        self.real.mkdir(mode=0o700)
        self.link = self.root / 'link'
        self.link.symlink_to(self.real)

    def serve(self, **state):
        with socket.socket() as probe:
            probe.bind(('127.0.0.1', 0))
            self.port = probe.getsockname()[1]
        process = subprocess.Popen(
            [BIN, 'serve'], cwd=self.root, text=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
            env={'PATH': os.environ['PATH'], 'HOME': str(self.root / 'home'), 'AGENT_RELAY_TOKEN': TOKEN,
                 'AGENT_RELAY_HOST': '127.0.0.1', 'AGENT_RELAY_PORT': str(self.port), 'AGENT_RELAY_PRESSURE_GUARD': '0',
                 'AGENT_RELAY_AGENTS_FILE': str(self.root / 'agents.json'), **state})
        self.addCleanup(process.stderr.close)
        self.addCleanup(process.wait)
        self.addCleanup(process.kill)
        return process

    def request(self, path, body=None):
        request = urllib.request.Request(
            f'http://127.0.0.1:{self.port}{path}', data=json.dumps(body).encode() if body else None,
            headers={'Authorization': 'Bearer ' + TOKEN, 'Content-Type': 'application/json'})
        with urllib.request.urlopen(request, timeout=10) as response:
            return json.load(response)

    def assert_runs_a_task(self, process):
        deadline = time.monotonic() + 10
        while True:
            self.assertIsNone(process.poll(), 'the relay did not start')
            try:
                self.request('/healthz')
                break
            except OSError:
                self.assertLess(time.monotonic(), deadline)
                time.sleep(.02)
        task = self.request('/v1/tasks', {'agentId': 'echo', 'input': 'through the link'})['id']
        self.assertEqual(self.request(f'/v1/tasks/{task}?waitMs=5000')['output'], 'through the link')

    def test_relay_runs_when_the_state_folder_is_a_symlink(self):
        self.assert_runs_a_task(self.serve(AGENT_RELAY_STATE_DIR=str(self.link)))
        self.assertTrue((self.real / 'executions.sqlite3').is_file())

    def test_relay_runs_when_a_parent_of_the_state_folder_is_a_symlink(self):
        self.assert_runs_a_task(self.serve(A2A_RELAY_STATE_DIR=str(self.link / 'new/state')))
        self.assertTrue((self.real / 'new/state/executions.sqlite3').is_file())

    def test_relay_runs_when_the_default_state_folder_is_behind_a_symlink(self):
        (self.root / 'home/.local').mkdir(parents=True)
        (self.root / 'home/.local/state').symlink_to(self.real)
        self.assert_runs_a_task(self.serve())
        self.assertTrue((self.real / 'agent-relay-native/executions.sqlite3').is_file())

    def test_a_symlinked_database_inside_the_state_folder_is_still_refused(self):
        elsewhere = self.root / 'elsewhere.sqlite3'
        elsewhere.touch(mode=0o600)
        (self.real / 'executions.sqlite3').symlink_to(elsewhere)
        process = self.serve(AGENT_RELAY_STATE_DIR=str(self.real))
        self.assertNotEqual(process.wait(10), 0)
        self.assertEqual(elsewhere.stat().st_size, 0)


if __name__ == '__main__':
    unittest.main()
