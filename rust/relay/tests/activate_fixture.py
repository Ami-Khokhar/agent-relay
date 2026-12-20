"""Drive the real activation CLI with disposable Git, state and loopback relay."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / 'test'), str(ROOT / 'src')]
from test_update_activation import _Fixture, _run_git, TXN, CAPABILITY
import update_transaction as tx

for mode in ("success", "failure", "recover", "recover_stale"):
    failing = mode == "failure"
    with _Fixture() as f:
        base = f.state.parent
        state = base / 'agent-relay'
        f.state.rename(state)
        staging = state / 'staging'
        staging.mkdir(mode=0o700)
        stage = staging / 'stage-fixture'
        f.stage.rename(stage)
        receipt_path = stage / 'stage-receipt.json'
        receipt = json.loads(receipt_path.read_text())
        receipt['stage'] = str(stage)
        receipt_path.write_text(json.dumps(receipt))
        record = tx.read_journal(state)
        record['stage']['path'] = str(stage)
        record['binding'] = tx.install_fingerprint(state)
        record['drain']['transactionId'] = TXN
        record['state'] = [{'path': str(p), 'digest': hashlib.sha256(p.read_bytes()).hexdigest()} for p in (state / 'consent.json', receipt_path)]
        if mode.startswith('recover'):
            _run_git('-C', str(f.repo), '-c', 'protocol.file.allow=always', 'fetch', str(stage), f.target)
            _run_git('-C', str(f.repo), 'checkout', '-q', '--detach', f.target)
            record['phase'] = 'restarted'
        tx._write_journal(state, record)
        if mode == 'recover': (state / 'update' / tx.BARRIER_NAME).unlink()
        if mode == 'recover_stale':
            path = state / 'update' / tx.BARRIER_NAME
            stale = json.loads(path.read_text()); stale['phase'] = 'activating'; path.write_text(json.dumps(stale))
        unit = f.home / '.config/systemd/user/agent-relay.service'
        unit.parent.mkdir(parents=True)
        unit.write_text('[Service]\nWorkingDirectory=%s\nExecStart=/usr/bin/python3 %s/src/server.py\n' % (f.repo, f.repo))
        serving = [f.target if mode.startswith('recover') else f.old]
        calls = []
        held = [True]
        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args): pass
            def answer(self, code, body):
                data = json.dumps(body).encode(); self.send_response(code)
                self.send_header('Content-Length', str(len(data))); self.end_headers(); self.wfile.write(data)
            def do_GET(self):
                assert self.headers.get('Authorization') == 'Bearer synthetic'
                calls.append(('GET', self.path.split('?')[0]))
                if self.path == '/v1/agents': self.answer(200, {'revision': {'commit': serving[0]}}); return
                if self.path == '/v1/admin/update/state': self.answer(200, {'admissionClosed': True, 'barrier': {'transactionId': TXN}}); return
                if not held[0]: self.answer(409, {'error':'drain_not_held'}); return
                self.answer(200, dict(transactionId=TXN, revision=f.old, held=True, quiesced=True, active=0, queued=0, workflows=0))
            def do_POST(self):
                calls.append(('POST', self.path))
                if self.path == '/fixture/restart':
                    if failing: self.answer(503, {'error':'restart_failed'}); return
                    serving[0] = _run_git('-C', str(f.repo), 'rev-parse', 'HEAD')
                current = tx.read_journal(state)
                closed = current is not None and current['phase'] not in ('activated', 'rolled_back')
                self.answer(200, {'admissionClosed': closed, 'barrier': {'transactionId': TXN} if closed else None})
            def do_DELETE(self):
                calls.append(('DELETE', self.path))
                body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                assert body == {'transactionId': TXN, 'revision': f.old, 'capability': CAPABILITY}
                held[0] = False
                self.answer(200, {'released': True, 'transactionId': TXN})
        server = HTTPServer(('127.0.0.1', 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True); thread.start()
        try:
            env = os.environ.copy()
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID', 'XDG_CONFIG_HOME'):
                env.pop(key, None)
            env.update(HOME=str(f.home), XDG_STATE_HOME=str(base), AGENT_RELAY_URL='http://127.0.0.1:%d' % server.server_port, AGENT_RELAY_TOKEN='synthetic', RELAY_ACTIVATE_CHILD='1', RELAY_FIXTURE_INSTALLATION=str(f.repo))
            if failing: env['RELAY_FIXTURE_FAIL'] = '1'
            if mode.startswith('recover'): env['RELAY_FIXTURE_RECOVER'] = '1'
            result = subprocess.run([sys.argv[1], '--exact', 'release_operations::tests::activation_cli_fixture', '--nocapture'], env=env, text=True, capture_output=True, timeout=30)
            assert result.returncode == 0, result.stdout + result.stderr
            assert _run_git('-C', str(f.repo), 'rev-parse', 'HEAD') == (f.old if failing or mode.startswith('recover') else f.target)
            assert ('POST', '/fixture/restart') in calls
            assert (('DELETE', '/v1/admin/update/drain') in calls) == (failing or mode.startswith('recover'))
            assert tx.read_journal(state) is None
            assert not (state / 'update' / tx.BARRIER_NAME).exists()
        finally:
            server.shutdown(); thread.join(); server.server_close()
