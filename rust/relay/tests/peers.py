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
import threading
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
    def __init__(self, root, name, token, agents=None):
        self.root = Path(root) / name
        self.root.mkdir()
        self.state = self.root / 'state'
        self.token = token
        self.port = free_port()
        registry = self.root / 'agents.json'
        registry.write_text(json.dumps({'agents': agents or [{'id': 'echo', 'command': '/bin/echo'}]}))
        env = dict(os.environ, AGENT_RELAY_STATE_DIR=str(self.state), AGENT_RELAY_TOKEN=token,
                   AGENT_RELAY_PORT=str(self.port), AGENT_RELAY_AGENTS_FILE=str(registry),
                   AGENT_RELAY_PREFERENCES_FILE=str(self.root / 'preferences.json'),
                   XDG_STATE_HOME=str(self.root / 'xdg-state'),
                   XDG_CONFIG_HOME=str(self.root / 'xdg-config'))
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
                if (self.state / 'device-id').exists():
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

    def peer_post(self, dest, path, body):
        raw = json.dumps(body, separators=(',', ':'))
        stamp = '%.3f' % time.time()
        mac = hmac.new(self.secret(dest.device()).encode(),
                       ('POST\n%s\n%s\n%s' % (path, raw, stamp)).encode(), hashlib.sha256).hexdigest()
        return dest.request('POST', path, body, token=False,
                            headers={'Authorization': 'Peer %s:%s:%s' % (self.device(), stamp, mac)})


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
        stamp = '%.3f' % time.time()
        mac = hmac.new(src.secret(dest.device()).encode(),
                       ('POST\n%s\n%s\n%s' % (path, raw, stamp)).encode(), hashlib.sha256).hexdigest()
        return dest.request('POST', path, body, token=False,
                            headers={'Authorization': 'Peer %s:%s:%s' % (src.device(), stamp, mac)})

    def test_owner_confirmed_pairing_auth_revoke_and_project_scope(self):
        self.pair()
        status, ping = self.peer_post(self.a, self.b, '/v1/peer/ping', {})
        self.assertEqual((status, ping['ok'], ping['peer']), (200, True, self.b.device()))
        denied = self.a.request('POST', '/v1/peer/ping', {}, token=False,
                                headers={'Authorization': 'Peer %s:%.3f:%s' % (
                                    self.b.device(), time.time(), '00' * 32)})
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

    def test_offer_is_single_use_and_cannot_escalate_or_replace_a_peer(self):
        offer = self.pair()
        reused = self.a.request('POST', '/v1/peer/pair', {
            'nonce': offer['nonce'], 'deviceId': self.b.device(), 'url': self.b.url(),
            'permissions': ['events.read', 'tasks.delegate'], 'projects': ['alpha']}, token=False)
        self.assertEqual(reused[0], 401, reused)
        listed = self.a.request('GET', '/v1/peers')[1]['peers']
        peer = [row for row in listed if row['deviceId'] == self.b.device()][0]
        self.assertEqual(peer['permissions'], ['events.read'])
        status, fresh = self.a.request('POST', '/v1/peers/offers', {})
        self.assertEqual(status, 200, fresh)
        taken = self.a.request('POST', '/v1/peer/pair', {
            'nonce': fresh['nonce'], 'deviceId': self.b.device(), 'url': self.b.url(),
            'permissions': ['events.read', 'tasks.delegate'], 'projects': ['alpha']}, token=False)
        self.assertEqual(taken[0], 409, taken)
        self.assertEqual(taken[1]['error'], 'already_paired')
        listed = self.a.request('GET', '/v1/peers')[1]['peers']
        peer = [row for row in listed if row['deviceId'] == self.b.device()][0]
        self.assertEqual(peer['permissions'], ['events.read'])
        self.assertTrue(peer['confirmed'])

    def test_one_owner_confirm_does_not_authorize_peer_calls(self):
        status, offer = self.a.request('POST', '/v1/peers/offers', {})
        self.assertEqual(status, 200, offer)
        status, joined = self.b.request('POST', '/v1/peers/join', {
            'peerUrl': self.a.url(), 'nonce': offer['nonce'], 'localUrl': self.b.url(),
            'permissions': ['events.read'], 'projects': ['alpha']})
        self.assertEqual(status, 200, joined)
        status, confirmed = self.a.request('POST', '/v1/peers/%s/confirm' % self.b.device(), {})
        self.assertEqual(status, 200, confirmed)
        self.assertTrue(confirmed['confirmed'])
        self.assertFalse(confirmed['remoteConfirmed'])
        ping = self.peer_post(self.a, self.b, '/v1/peer/ping', {})
        self.assertEqual(ping[0], 401, ping)

    def test_concurrent_confirms_do_not_block_peer_listing(self):
        status, offer = self.a.request('POST', '/v1/peers/offers', {})
        self.assertEqual(status, 200, offer)
        status, joined = self.b.request('POST', '/v1/peers/join', {
            'peerUrl': self.a.url(), 'nonce': offer['nonce'], 'localUrl': self.b.url(),
            'permissions': ['events.read'], 'projects': ['alpha']})
        self.assertEqual(status, 200, joined)
        results = {}

        def confirm(name, peer, other):
            results[name] = peer.request('POST', '/v1/peers/%s/confirm' % other.device(), {})

        threads = [threading.Thread(target=confirm, args=('a', self.a, self.b)),
                   threading.Thread(target=confirm, args=('b', self.b, self.a))]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(8)
        self.assertEqual(results['a'][0], 200, results)
        self.assertEqual(results['b'][0], 200, results)
        self.assertEqual(self.a.request('GET', '/v1/peers')[0], 200)
        self.assertEqual(self.b.request('GET', '/v1/peers')[0], 200)
        ping = self.peer_post(self.a, self.b, '/v1/peer/ping', {})
        self.assertEqual(ping[0], 200, ping)


if __name__ == '__main__':
    unittest.main()
