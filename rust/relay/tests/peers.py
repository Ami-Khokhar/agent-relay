#!/usr/bin/env python3
"""Two real Relay processes pairing over loopback with owner confirmation."""
import hashlib
import hmac
import json
import os
from pathlib import Path
import socket
import sqlite3
import subprocess
import tempfile
import time
import unittest
import urllib.error
import urllib.request

BIN = Path(__file__).resolve().parents[1] / 'target/debug/agent-relay'


def free_port():
    sock = socket.socket()
    sock.bind(('127.0.0.1', 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


class Peer:
    def __init__(self, root, name, token):
        self.root = Path(root) / name
        self.root.mkdir()
        self.state = self.root / 'state'
        self.token = token
        self.port = free_port()
        agents = self.root / 'agents.json'
        agents.write_text(json.dumps({'agents': [{'id': 'echo', 'command': '/bin/echo'}]}))
        env = dict(os.environ, AGENT_RELAY_STATE_DIR=str(self.state), AGENT_RELAY_TOKEN=token,
                   AGENT_RELAY_PORT=str(self.port), AGENT_RELAY_AGENTS_FILE=str(agents),
                   AGENT_RELAY_PREFERENCES_FILE=str(self.root / 'preferences.json'))
        for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN',
                    'AGENT_RELAY_PARENT_TASK_ID', 'AGENT_RELAY_URL'):
            env.pop(key, None)
        self.env = env
        self.start()

    def start(self):
        self.proc = subprocess.Popen([str(BIN), 'serve'], env=self.env,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(self.proc.stderr.read().decode())
            try:
                self.request('GET', '/v1/status')
                return
            except (OSError, urllib.error.URLError, json.JSONDecodeError):
                time.sleep(0.05)
        raise RuntimeError(name + ' did not start')

    def stop(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        self.proc.stderr.close()

    def request(self, method, path, body=None, token=None, headers=None):
        hdrs = {'Content-Type': 'application/json'}
        if token is not False:
            hdrs['Authorization'] = 'Bearer ' + (token or self.token)
        if headers:
            hdrs.update(headers)
        data = None if body is None else json.dumps(body, separators=(',', ':')).encode()
        req = urllib.request.Request('http://127.0.0.1:%d%s' % (self.port, path),
                                     data=data, headers=hdrs, method=method)
        try:
            with urllib.request.urlopen(req, timeout=5) as response:
                return response.status, json.load(response)
        except urllib.error.HTTPError as exc:
            return exc.code, json.load(exc)

    def url(self):
        return 'http://127.0.0.1:%d' % self.port

    def device(self):
        return (self.state / 'device-id').read_text().strip()

    def secret(self, peer_id):
        db = sqlite3.connect(self.state / 'peers.sqlite3')
        row = db.execute('SELECT secret FROM peers WHERE device_id=?', (peer_id,)).fetchone()
        db.close()
        return row[0]


class DeviceTrustTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.a = Peer(self.tmp.name, 'a', 'token-a')
        self.b = Peer(self.tmp.name, 'b', 'token-b')
        self.addCleanup(self.a.stop)
        self.addCleanup(self.b.stop)

    def pair(self):
        status, offer = self.a.request('POST', '/v1/peers/offers', {})
        self.assertEqual(status, 200, offer)
        status, joined = self.b.request('POST', '/v1/peers/join', {
            'peerUrl': self.a.url(), 'nonce': offer['nonce'], 'localUrl': self.b.url(),
            'permissions': ['events.read'], 'projects': ['alpha']})
        self.assertEqual(status, 200, joined)
        self.assertEqual(self.a.request('POST', '/v1/peers/%s/confirm' % self.b.device(), {})[0], 200)
        self.assertEqual(self.b.request('POST', '/v1/peers/%s/confirm' % self.a.device(), {})[0], 200)
        self.assertEqual(self.a.secret(self.b.device()), self.b.secret(self.a.device()))
        return offer

    def peer_post(self, dest, src, path, body):
        raw = json.dumps(body, separators=(',', ':'))
        mac = hmac.new(src.secret(dest.device()).encode(),
                       ('POST\n%s\n%s' % (path, raw)).encode(), hashlib.sha256).hexdigest()
        return dest.request('POST', path, body, token=False,
                            headers={'Authorization': 'Peer %s:%s' % (src.device(), mac)})

    def test_owner_confirmed_pairing_auth_revoke_and_project_scope(self):
        self.pair()
        status, ping = self.peer_post(self.a, self.b, '/v1/peer/ping', {})
        self.assertEqual((status, ping['ok'], ping['peer']), (200, True, self.b.device()))
        denied = self.a.request('POST', '/v1/peer/ping', {}, token=False,
                                headers={'Authorization': 'Peer %s:%s' % (self.b.device(), '00' * 32)})
        self.assertEqual(denied[0], 401)
        allowed = self.peer_post(self.a, self.b, '/v1/peer/events', {'projectId': 'alpha'})
        self.assertEqual(allowed[0], 200, allowed)
        crossed = self.peer_post(self.a, self.b, '/v1/peer/events', {'projectId': 'beta'})
        self.assertEqual(crossed[0], 403, crossed)
        self.assertEqual(self.a.request('POST', '/v1/peers/%s/revoke' % self.b.device(), {})[0], 200)
        revoked = self.peer_post(self.a, self.b, '/v1/peer/ping', {})
        self.assertEqual(revoked[0], 401)
        public = self.b.request('POST', '/v1/peers/join', {
            'peerUrl': 'http://example.com', 'nonce': 'a' * 32, 'localUrl': self.b.url()})
        self.assertEqual(public[0], 400)


if __name__ == '__main__':
    unittest.main()
