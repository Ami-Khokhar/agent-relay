#!/usr/bin/env python3
"""Synthetic loopback exercise of the native rehearsal CLI."""
import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

ROOT = Path(__file__).resolve().parents[3]
BINARY = ROOT / 'rust/relay/target/debug/agent-relay'
sys.path.insert(0, str(ROOT / 'src'))
import release_identity

class Rehearsal(unittest.TestCase):
    def test_acquire_status_release_and_foreign_hold(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / 'source'
            source.mkdir(mode=0o700)
            def git(*args, cwd=source):
                return subprocess.check_output(['/usr/bin/git', *args], cwd=cwd, stderr=subprocess.DEVNULL, timeout=15).decode().strip()
            git('init', '-q')
            git('config', 'user.name', 'Synthetic')
            git('config', 'user.email', 'synthetic@example.invalid')
            git('remote', 'add', 'origin', 'https://github.com/Ami-Khokhar/agent-relay')
            (source / 'file').write_text('content\n')
            git('add', 'file')
            git('commit', '-qm', 'initial')
            commit = git('rev-parse', 'HEAD')
            state = root / 'state/agent-relay'
            staging = state / 'staging'
            staging.mkdir(parents=True, mode=0o700)
            stage = staging / 'stage-test'
            git('clone', '-q', '--no-hardlinks', str(source), str(stage), cwd=root)
            git('checkout', '-q', '--detach', commit, cwd=stage)
            os.chmod(stage, 0o700)
            manifest = json.dumps(dict(schema='agent-relay.update/v1', repository='Ami-Khokhar/agent-relay', version='v1.2.3', tag='v1.2.3', commit=commit, files=[dict(path='file', mode='100644', sha256=hashlib.sha256(b'content\n').hexdigest())])).encode()
            identity = dict(repository='Ami-Khokhar/agent-relay', releaseId=1, tag='v1.2.3', commit=commit, assetId=2, manifestDigest=hashlib.sha256(manifest).hexdigest(), publishedAt='now', assetUpdatedAt='now')
            digest = release_identity.identity_digest(identity)
            receipt = dict(schema='agent-relay.stage/v1', identity=identity, identityDigest=digest, manifestB64=base64.b64encode(manifest).decode(), sourceRoot=str(source), sourceCommit=commit, stage=str(stage), git='/usr/bin/git', createdAt=1)
            def private(path, value):
                path.write_text(value)
                path.chmod(0o600)
            private(stage / 'stage-receipt.json', json.dumps(receipt))
            private(state / 'device-id', 'a' * 32)
            private(state / 'consent.json', json.dumps(dict(schema='agent-relay.consent/v1', identity=identity, identityDigest=digest, tag='v1.2.3', commit=commit, installation=str(source), device='a'*32, nonce='b'*32, consumed=True)))
            requests = []
            mode = ['success']
            acquire_ids = []
            class Handler(BaseHTTPRequestHandler):
                def log_message(self, *args): pass
                def answer(self, body):
                    data = json.dumps(body).encode()
                    self.send_response(200)
                    self.send_header('Content-Length', str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
                def do_GET(self):
                    requests.append('GET ' + self.path.split('?')[0])
                    if self.path == '/healthz': self.answer(dict(revision=commit)); return
                    state_reply = dict(transactionId='test', revision=commit, held=True, quiesced=True, active=0, queued=0, workflows=0)
                    if mode[0] == 'malformed': del state_reply['queued']
                    self.answer(state_reply)
                def do_POST(self):
                    requests.append('POST')
                    body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                    acquire_ids.append(body['requestId'])
                    if mode[0] == 'recovery' and len(acquire_ids) == 1:
                        self.connection.shutdown(2)
                        self.connection.close()
                        return
                    recovered = mode[0] == 'recovery'
                    self.answer(dict(transactionId=body['transactionId'], revision=commit, held=True, quiesced=True, active=0, queued=0, workflows=0, capability='c'*64, reacquired=mode[0] == 'foreign' or recovered, recovered=recovered))
                def do_DELETE(self):
                    requests.append('DELETE')
                    body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                    if body['capability'] != 'c'*64: raise AssertionError('wrong capability')
                    self.answer(dict(released=True, transactionId=body['transactionId']))
            server = HTTPServer(('127.0.0.1', 0), Handler)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                env = os.environ.copy()
                for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                    env.pop(key, None)
                env.update(XDG_STATE_HOME=str(root / 'state'), AGENT_RELAY_URL='http://127.0.0.1:%d' % server.server_port, AGENT_RELAY_TOKEN='synthetic')
                def run():
                    return subprocess.run([str(BINARY), 'release', 'rehearse-drain', '--stage', str(stage), '--installation', str(source), '--transaction-id', 'test'], input=json.dumps(identity), text=True, capture_output=True, env=env, timeout=20)
                result = run()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(requests, ['GET /healthz', 'POST', 'GET /v1/admin/update/drain', 'DELETE'])
                self.assertNotIn('c'*64, result.stdout + result.stderr)
                requests.clear()
                mode[0] = 'foreign'
                result = run()
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(requests, ['GET /healthz', 'POST'])
                requests.clear()
                mode[0] = 'malformed'
                result = run()
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(requests, ['GET /healthz', 'POST', 'GET /v1/admin/update/drain', 'DELETE'])
                requests.clear()
                acquire_ids.clear()
                mode[0] = 'recovery'
                result = run()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(len(acquire_ids), 2)
                self.assertEqual(acquire_ids[0], acquire_ids[1])
                self.assertEqual(requests, ['GET /healthz', 'POST', 'POST', 'GET /v1/admin/update/drain', 'DELETE'])
            finally:
                server.shutdown()
                thread.join()
                server.server_close()

if __name__ == '__main__': unittest.main()
