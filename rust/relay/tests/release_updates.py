#!/usr/bin/env python3
"""Real-process acceptance for signed release discovery/notice/consent.

Drives the actual agent-relay binary (CLI + owner console) against a
controlled local feed and injected clock (AGENT_RELAY_RELEASE_FEED_DIR /
AGENT_RELAY_RELEASE_NOW, fixture trust only). Covers: one lookup across
concurrent checks, persisted jitter, snooze expiry, skip, disable switch,
invalid metadata / changed digest, v1.10 > v1.9, critical-security hold
and new decision, routine newer release keep/switch/cancel with deferred
reminder, cancellation surviving console restart, zero artifact reads
before consent (feed access log), no unsolicited JSON/pipe output, TTY
hint only, and console summary + CSRF/session actions.
"""
import calendar
import errno
import hashlib
import http.client
import io
import json
import os
import sqlite3
from pathlib import Path
import platform
import pty
import re
import select
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from doorway_dispatch import BINARY, door  # noqa: E402

ROOT = Path(__file__).resolve().parents[3]
EXAMPLE = ROOT / 'rust/relay/target/debug/examples/release_metadata_fixture'
SEED = '07' * 32
T0 = calendar.timegm((2026, 12, 24, 12, 0, 0, 0, 0, 0))
DAY = 86400
# What Python, the console and MCP report; the crate version differs.
INSTALLED = re.search(r'^version = "([^"]+)"', (ROOT / 'pyproject.toml').read_text(), re.M).group(1)


def read_pty(master, timeout=0.2):
    """Read one PTY chunk; return None on timeout and b'' on EOF/EIO."""
    if not select.select([master], [], [], timeout)[0]:
        return None
    try:
        return os.read(master, 4096)
    except OSError as exc:
        if exc.errno == errno.EIO:  # Linux PTY reports EIO after the slave closes.
            return b''
        raise


def host_platform():
    machine = platform.machine().lower()
    arch = 'x86_64' if machine == 'x86_64' else 'aarch64'
    os_name = 'linux' if sys.platform.startswith('linux') else 'macos'
    return f'{os_name}-{arch}'


def rfc(epoch):
    return time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime(epoch))


def notice_version_ready(store, version):
    if not Path(store).exists():
        return False
    try:
        with sqlite3.connect(store) as db:
            return db.execute(
                "SELECT COUNT(*) FROM notices WHERE version=?", (version,)
            ).fetchone()[0] == 1
    except sqlite3.OperationalError:
        return False


class ReleaseUpdates(unittest.TestCase):
    declared_size = None  # overrides the signed artifact size

    @classmethod
    def setUpClass(cls):
        if not BINARY.exists():
            subprocess.run(['cargo', 'build', '--locked', '--manifest-path',
                            str(ROOT / 'rust/relay/Cargo.toml')],
                           check=True, timeout=1200, capture_output=True)
        if not EXAMPLE.exists():
            subprocess.run(['cargo', 'build', '--locked', '--manifest-path',
                            str(ROOT / 'rust/relay/Cargo.toml'), '--example',
                            'release_metadata_fixture'],
                           check=True, timeout=1200, capture_output=True)

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name).resolve()
        self.home = self.root / 'home'
        self.state_home = self.root / 'state-home'
        self.tmpdir = self.root / 'tmpdir'
        self.install = self.root / 'install'
        self.feed = self.root / 'feed'
        for p in (self.home, self.state_home, self.tmpdir, self.install, self.feed):
            p.mkdir(mode=0o700)
        self.platform = host_platform()
        os_name, arch = self.platform.split('-', 1)
        pack_arch = 'arm64' if arch == 'aarch64' else arch
        self.artifact_name = f'agent-relay-native-{os_name}-{pack_arch}.tar.gz'
        self.artifact_bytes = b'fixture artifact bytes (never fetched pre-consent)'
        (self.feed / self.artifact_name).write_bytes(self.artifact_bytes)
        (self.feed / self.artifact_name).chmod(0o600)
        self.trust = self.root / 'trust.json'
        self.set_feed(version='1.3.0', sequence=12, severity='routine',
                      category='feature', affected=[], now=T0)

    def tearDown(self):
        self.stop_console()
        self.tmp.cleanup()

    # ---------- fixture helpers ----------
    def payload(self, version, sequence, severity, category, affected, now):
        commit = hashlib.sha256(f'commit-{version}'.encode()).hexdigest()[:40]
        manifest = {'schema': 'agent-relay.update/v1',
                    'repository': 'Ami-Khokhar/agent-relay',
                    'version': f'v{version}', 'tag': f'v{version}', 'commit': commit,
                    'files': [{'path': 'src/main.rs', 'mode': '100644',
                               'sha256': 'd' * 64}]}
        mbytes = json.dumps(manifest).encode()
        return {
            'schema': 'agent-relay.release-payload/v1',
            'repository': 'Ami-Khokhar/agent-relay',
            'sequence': sequence,
            'issuedAt': rfc(now - 3600),
            'expiresAt': rfc(now + 7 * DAY),
            'version': version, 'tag': f'v{version}', 'commit': commit,
            'platform': self.platform,
            'artifact': {'name': self.artifact_name,
                         'sha256': hashlib.sha256(self.artifact_bytes).hexdigest(),
                         'size': self.declared_size or len(self.artifact_bytes)},
            'manifest': {'name': 'agent-relay-manifest.json',
                         'sha256': hashlib.sha256(mbytes).hexdigest()},
            'severity': severity, 'category': category,
            'affectedVersions': affected,
            'notes': f'fixture release {version}',
            'dataSchema': 1, 'readsDataSchemas': [1],
        }

    def sign(self, payload, seed=SEED):
        pfile = self.root / 'payload.json'
        pfile.write_text(json.dumps(payload))
        out = subprocess.run([str(EXAMPLE), str(pfile), seed], capture_output=True,
                             text=True, timeout=60, check=True).stdout
        envelope, trust = out.split('---TRUST---')
        return envelope.strip(), trust.strip()

    def set_feed(self, version, sequence, severity, category, affected, now, seed=SEED, tag=None):
        payload = self.payload(version, sequence, severity, category, affected, now)
        envelope, trust = self.sign(payload, seed)
        if tag == 'tampered':
            env = json.loads(envelope)
            env['payload']['version'] = '9.9.9'
            env['payload']['tag'] = 'v9.9.9'
            envelope = json.dumps(env)
        (self.feed / 'agent-relay-release-metadata.json').write_text(envelope)
        (self.feed / 'agent-relay-release-metadata.json').chmod(0o600)
        if seed == SEED:  # wrong-key cases must not replace the installed trust
            trust_obj = json.loads(trust)
            self.trust.write_text(json.dumps(trust_obj))
            self.trust.chmod(0o600)
        listing = [{'tag_name': f'v{version}', 'assets': [
            {'name': 'agent-relay-release-metadata.json', 'id': 1},
            {'name': self.artifact_name, 'id': 2}]}]
        (self.feed / 'releases.json').write_text(json.dumps(listing))
        (self.feed / 'releases.json').chmod(0o600)
        log = self.feed / 'access.log'
        if log.exists():
            log.unlink()
        return payload

    def access_log(self):
        log = self.feed / 'access.log'
        return log.read_text() if log.exists() else ''

    def env(self, now=T0, **extra):
        env = {k: v for k, v in os.environ.items()
               if not k.startswith('AGENT_RELAY_')}
        env.update({
            'HOME': str(self.home),
            'XDG_STATE_HOME': str(self.state_home),
            'TMPDIR': str(self.tmpdir),
            'AGENT_RELAY_RELEASE_TRUST_FILE': str(self.trust),
            'AGENT_RELAY_RELEASE_FEED_DIR': str(self.feed),
            'AGENT_RELAY_RELEASE_NOW': str(now),
        })
        env.update(extra)
        return env

    def cli(self, *args, now=T0, expect=0, **extra):
        r = subprocess.run([str(BINARY), *args], env=self.env(now, **extra),
                           capture_output=True, text=True, timeout=60)
        if expect == 0:
            self.assertEqual(r.returncode, 0, f'{args}: {r.stderr}')
        return r

    def updates(self, now=T0, **extra):
        r = self.cli('release', 'updates', '--json', '--installed', '1.2.0',
                     '--installation', str(self.install), now=now, **extra)
        # Piped --json output must be pure JSON with nothing unsolicited.
        return json.loads(r.stdout)

    def check(self, now=T0, **extra):
        r = self.cli('release', 'updates', '--check', '--json', '--installed', '1.2.0',
                     '--installation', str(self.install), now=now, **extra)
        data = json.loads(r.stdout)
        if 'outcome' not in data and 'checkOutcome' in data:
            data['outcome'] = data['checkOutcome']  # success returns the listing
        return data, r

    def pending(self, listing, version=None):
        rows = [p for p in listing['pending'] if version is None or p['version'] == version]
        return rows

    # ---------- console helpers ----------
    def start_console(self, now=T0, installed='1.2.0'):
        inbox, local = self.root / 'inbox', self.root / 'local'
        for state in (inbox, local):
            state.mkdir(mode=0o700, exist_ok=True)
            db = door.connect(state / 'lab.sqlite3')
            db.close()
            (state / 'lab.sqlite3').chmod(0o600)
        path = inbox / 'inbox-profiles.json'
        path.write_text('["safe"]')
        path.chmod(0o600)
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        self.console_port = port
        command = [str(BINARY), 'console', '--inbox-state', str(inbox),
                   '--local-state', str(local), '--port', str(port),
                   '--release-installation', str(self.install),
                   '--release-installed', installed]
        master, slave = pty.openpty()
        self.console_master = master
        self.console_proc = subprocess.Popen(command, env=self.env(now),
                                             stdout=slave, stderr=slave)
        os.close(slave)
        output = b''
        deadline = time.monotonic() + 15
        while b'One-time code:' not in output and time.monotonic() < deadline:
            chunk = read_pty(master)
            if chunk is None:
                continue
            if not chunk:
                break
            output += chunk
        self.assertIn(b'One-time code:', output, output.decode(errors='replace'))
        code = re.search(rb'One-time code: ([A-Za-z0-9_-]+)', output).group(1).decode()
        self.console_origin = f'http://127.0.0.1:{port}'
        status, headers, body = self.console_request(
            'POST', '/api/console/v1/session', {'code': code},
            {'Origin': self.console_origin})
        self.assertEqual(status, 200, body)
        self.console_cookie = headers['Set-Cookie'].split(';')[0]
        self.console_csrf = json.loads(body)['csrf']

    def stop_console(self):
        proc = getattr(self, 'console_proc', None)
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
            self.console_proc = None
        master = getattr(self, 'console_master', None)
        if master is not None:
            os.close(master)
            self.console_master = None

    def console_request(self, method, path, data=None, headers=None):
        conn = http.client.HTTPConnection('127.0.0.1', self.console_port, timeout=10)
        body = json.dumps(data).encode() if data is not None else None
        h = dict(headers or {})
        if body is not None:
            h['Content-Type'] = 'application/json'
        conn.request(method, path, body, h)
        response = conn.getresponse()
        contents = response.read()
        status, hdr = response.status, dict(response.getheaders())
        conn.close()
        return status, hdr, contents

    def console_release(self, action, data):
        headers = {'Origin': self.console_origin, 'Cookie': self.console_cookie,
                   'X-Console-CSRF': self.console_csrf}
        status, _, body = self.console_request(
            'POST', f'/api/console/v1/release/{action}', data, headers)
        return status, json.loads(body) if body else {}

    def console_summary_release(self):
        headers = {'Cookie': self.console_cookie}
        status, _, body = self.console_request('GET', '/api/console/v1/summary',
                                                None, headers)
        self.assertEqual(status, 200, body)
        return json.loads(body)['release']

    # ---------- the flow ----------
    def write_native_definition(self, binary, port, token, agents):
        """Write the installer-exact native service definition under HOME."""
        state = self.home / '.local/state/agent-relay-native-service'
        xdg = state / 'xdg'
        for path in (state, xdg, state / 'xdg' / 'agent-relay'):
            path.mkdir(parents=True, exist_ok=True)
            path.chmod(0o700)
        if sys.platform.startswith('linux'):
            unit = self.home / '.config/systemd/user/agent-relay-native.service'
            unit.parent.mkdir(parents=True, exist_ok=True)
            text = (
                '# installed by agent-relay native service installer v1\n'
                '[Unit]\n'
                'Description=Agent Relay native service\n'
                '[Service]\n'
                f'ExecStart="{binary}" serve\n'
                'Environment="AGENT_RELAY_HOST=127.0.0.1"\n'
                f'Environment="AGENT_RELAY_PORT={port}"\n'
                f'Environment="AGENT_RELAY_STATE_DIR={state}"\n'
                f'Environment="XDG_STATE_HOME={xdg}"\n'
                f'Environment="AGENT_RELAY_AGENTS_FILE={agents}"\n'
                f'Environment="AGENT_RELAY_TOKEN_FILE={token}"\n'
                'UnsetEnvironment=AGENT_RELAY_TOKEN A2A_RELAY_TOKEN A2A_RELAY_TOKEN_FILE '
                'AGENT_RELAY_WORKER_TOKEN AGENT_RELAY_TEAM_TOKEN AGENT_RELAY_PARENT_TASK_ID\n'
                'Restart=on-failure\n'
                '[Install]\n'
                'WantedBy=default.target\n'
            )
        else:
            unit = self.home / 'Library/LaunchAgents/com.agent-relay.native.plist'
            unit.parent.mkdir(parents=True, exist_ok=True)
            text = (
                '<?xml version="1.0" encoding="UTF-8"?>\n'
                '<!--\n'
                '# installed by agent-relay native service installer v1\n'
                '-->\n'
                '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" '
                '"http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n'
                '<plist version="1.0"><dict>\n'
                '<key>Label</key><string>com.agent-relay.native</string>\n'
                f'<key>ProgramArguments</key><array><string>{binary}</string>'
                '<string>serve</string></array>\n'
                '<key>EnvironmentVariables</key><dict>\n'
                '<key>AGENT_RELAY_HOST</key><string>127.0.0.1</string>\n'
                f'<key>AGENT_RELAY_PORT</key><string>{port}</string>\n'
                f'<key>AGENT_RELAY_STATE_DIR</key><string>{state}</string>\n'
                f'<key>XDG_STATE_HOME</key><string>{xdg}</string>\n'
                f'<key>AGENT_RELAY_AGENTS_FILE</key><string>{agents}</string>\n'
                f'<key>AGENT_RELAY_TOKEN_FILE</key><string>{token}</string>\n'
                '<key>AGENT_RELAY_TOKEN</key><string></string>'
                '<key>A2A_RELAY_TOKEN</key><string></string>\n'
                '<key>A2A_RELAY_TOKEN_FILE</key><string></string>\n'
                '</dict><key>RunAtLoad</key><true/><key>KeepAlive</key>'
                '<dict><key>SuccessfulExit</key><false/></dict>\n'
                '</dict></plist>\n'
            )
        unit.write_text(text)
        unit.chmod(0o600)
        return state, xdg

    def test_service_discovery_and_shell_decision_share_owner_state(self):
        registry = self.root / 'agents.json'
        registry.write_text(json.dumps({'agents': []}))
        registry.chmod(0o600)
        token = self.root / 'token'
        token.write_text('fixture-owner-token\n')
        token.chmod(0o600)
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        service_state, service_xdg = self.write_native_definition(
            BINARY.resolve(), port, token, registry)
        other_cwd = self.root / 'other-cwd'
        other_cwd.mkdir(mode=0o700)
        unrelated_xdg = self.root / 'unrelated-shell-xdg'
        unrelated_xdg.mkdir(mode=0o700)
        env = self.env(AGENT_RELAY_TOKEN='fixture-owner-token',
                       AGENT_RELAY_PORT=str(port),
                       AGENT_RELAY_STATE_DIR=str(service_state),
                       XDG_STATE_HOME=str(service_xdg),
                       AGENT_RELAY_AGENTS_FILE=str(registry))
        shell = self.env()
        shell['XDG_STATE_HOME'] = str(unrelated_xdg)
        shell.pop('AGENT_RELAY_STATE_DIR', None)
        proc = subprocess.Popen([str(BINARY), 'serve'], env=env,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            deadline = time.monotonic() + 15
            store = service_xdg / 'agent-relay' / 'release-notices.sqlite3'
            noticed = False
            while time.monotonic() < deadline and not noticed:
                if proc.poll() is not None:
                    self.fail(f'service exited: {proc.stderr.read().decode()}')
                noticed = notice_version_ready(store, '1.3.0')
                if not noticed:
                    time.sleep(0.05)
            self.assertTrue(noticed, 'service discovery must persist one notice')
            self.assertIn('lookup releases.json', self.access_log())
            self.assertNotIn('artifact ', self.access_log())
            listing = subprocess.run(
                [str(BINARY), 'release', 'updates', '--json', '--installed', '1.2.0'],
                env=shell, cwd=str(other_cwd), capture_output=True, text=True, timeout=60)
            self.assertEqual(listing.returncode, 0, listing.stderr)
            data = json.loads(listing.stdout)
            rows = self.pending(data, '1.3.0')
            self.assertEqual(len(rows), 1, data)
            digest = rows[0]['identityDigest']
            self.assertTrue(rows[0]['visible'])
            again = subprocess.run(
                [str(BINARY), 'release', 'updates', '--json', '--installed', '1.2.0'],
                env=shell, cwd=str(other_cwd), capture_output=True, text=True, timeout=60)
            self.assertEqual(again.returncode, 0, again.stderr)
            again_rows = self.pending(json.loads(again.stdout), '1.3.0')
            self.assertEqual(len(again_rows), 1, again.stdout)
            snooze = subprocess.run(
                [str(BINARY), 'release', 'notice', '--action', 'snooze',
                 '--identity-digest', digest],
                env=shell, cwd=str(other_cwd), capture_output=True, text=True, timeout=60)
            self.assertEqual(snooze.returncode, 0, snooze.stderr)
        finally:
            proc.terminate()
            proc.communicate(timeout=10)
        restarted = subprocess.run(
            [str(BINARY), 'release', 'updates', '--json', '--installed', '1.2.0'],
            env=shell, cwd=str(other_cwd), capture_output=True, text=True, timeout=60)
        self.assertEqual(restarted.returncode, 0, restarted.stderr)
        restarted_rows = self.pending(json.loads(restarted.stdout), '1.3.0')
        self.assertEqual(len(restarted_rows), 1, restarted.stdout)
        self.assertEqual(restarted_rows[0]['state'], 'snoozed')
        self.assertFalse(restarted_rows[0]['visible'])
        other_home = self.root / 'other-home'
        other_home.mkdir(mode=0o700)
        isolated = dict(shell)
        isolated['HOME'] = str(other_home)
        isolated['XDG_STATE_HOME'] = str(other_home / 'xdg')
        foreign = subprocess.run(
            [str(BINARY), 'release', 'updates', '--json', '--installed', '1.2.0'],
            env=isolated, cwd=str(other_cwd), capture_output=True, text=True, timeout=60)
        self.assertEqual(foreign.returncode, 0, foreign.stderr)
        self.assertEqual(self.pending(json.loads(foreign.stdout), '1.3.0'), [])
        self.assertFalse((unrelated_xdg / 'agent-relay' / 'release-notices.sqlite3').exists())

    def test_uninitialized_notice_store_is_not_ready(self):
        store = self.root / 'release-notices.sqlite3'
        sqlite3.connect(store).close()
        self.assertTrue(store.exists())
        self.assertFalse(notice_version_ready(store, '1.3.0'))

    def test_existing_notice_preferences_survive_native_path_resolution(self):
        env = self.env()
        env.pop('XDG_STATE_HOME', None)
        check = subprocess.run(
            [str(BINARY), 'release', 'updates', '--check', '--json', '--installed', '1.2.0'],
            env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(check.returncode, 0, check.stderr)
        listing = json.loads(check.stdout)
        digest = self.pending(listing, '1.3.0')[0]['identityDigest']
        skip = subprocess.run(
            [str(BINARY), 'release', 'notice', '--action', 'skip', '--identity-digest', digest],
            env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(skip.returncode, 0, skip.stderr)
        legacy = self.home / '.local/state/agent-relay' / 'release-notices.sqlite3'
        self.assertTrue(legacy.exists())
        token = self.root / 'token'
        token.write_text('tok\n')
        token.chmod(0o600)
        agents = self.root / 'agents.json'
        agents.write_text('{}')
        agents.chmod(0o600)
        self.write_native_definition(BINARY.resolve(), 43125, token, agents)
        retained = subprocess.run(
            [str(BINARY), 'release', 'updates', '--json', '--installed', '1.2.0'],
            env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(retained.returncode, 0, retained.stderr)
        data = json.loads(retained.stdout)
        self.assertIn('1.3.0', data['skippedVersions'])
        resolved = (self.home / '.local/state/agent-relay-native-service/xdg/agent-relay'
                    / 'release-notices.sqlite3')
        self.assertTrue(resolved.exists())

    def test_owner_service_schedules_signed_feed_check(self):
        registry = self.root / 'agents.json'
        registry.write_text(json.dumps({'agents': []}))
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        env = self.env(AGENT_RELAY_TOKEN='fixture-owner-token',
                       AGENT_RELAY_PORT=str(port),
                       AGENT_RELAY_STATE_DIR=str(self.root / 'service-state'),
                       AGENT_RELAY_AGENTS_FILE=str(registry))
        proc = subprocess.Popen([str(BINARY), 'serve'], env=env,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline and not self.access_log():
                if proc.poll() is not None:
                    self.fail(f'service exited: {proc.stderr.read().decode()}')
                time.sleep(0.05)
            self.assertIn('lookup releases.json', self.access_log())
            self.assertNotIn('artifact ', self.access_log())
        finally:
            proc.terminate()
            proc.communicate(timeout=10)

    def release(self, version, sequence, installed=None, severity='routine'):
        """Publish one signed release and check for it from the default or given version."""
        self.set_feed(version=version, sequence=sequence, severity=severity,
                      category='feature', affected=[], now=T0)
        extra = ['--installed', installed] if installed else []
        self.cli('release', 'updates', '--check', '--json', *extra,
                 '--installation', str(self.install))

    def listing(self, *args):
        return json.loads(self.cli('release', 'updates', '--json',
                                   '--installation', str(self.install), *args).stdout)

    def test_release_not_newer_than_installed_is_neither_offered_nor_approvable(self):
        self.release('0.2.0', 12, installed='0.1.0')
        digest = self.pending(self.listing('--installed', '0.1.0'))[0]['identityDigest']
        listing = self.listing()
        self.assertEqual(listing['installedVersion'], INSTALLED)
        self.assertEqual(listing['pending'], [])
        refused = self.cli('release', 'approve-release', '--identity-digest', digest,
                           '--installation', str(self.install), expect=None)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn('not newer than the installed version', refused.stderr)
        self.start_console(installed='0.2.0')
        self.assertEqual(self.console_summary_release()['pending'], [])
        status, body = self.console_release(
            'approve', {'identityDigest': digest, 'version': '0.2.0', 'confirm': True})
        self.assertEqual(status, 400, body)

    def test_approval_without_a_terminal_is_refused_and_records_nothing(self):
        self.check()
        digest = self.pending(self.updates(), '1.3.0')[0]['identityDigest']
        refused = self.cli('release', 'approve-release', '--identity-digest', digest,
                           '--installation', str(self.install), expect=None)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn('interactive terminal', refused.stderr)
        self.assertIsNone(self.updates()['approved'])

    def end_approval(self, digest, state):
        """Store the state the native updater (or a skip) would leave behind."""
        with sqlite3.connect(self.state_home / 'agent-relay/release-notices.sqlite3') as db:
            db.execute('UPDATE approvals SET state=? WHERE identity_digest=?', (state, digest))
            db.execute('UPDATE notices SET state=?, decided_at=? WHERE identity_digest=?',
                       (state, T0, digest))

    def test_failed_release_can_be_approved_again_only_explicitly(self):
        self.release('1.3.0', 12, installed='1.2.0')
        row = self.pending(self.listing('--installed', '1.2.0'))[0]
        digest = row['identityDigest']
        approve = {'identityDigest': digest, 'version': '1.3.0', 'confirm': True}
        self.approve_via_pty(digest, '1.3.0', row['commit'], now=T0)
        self.end_approval(digest, 'failed')
        self.release('1.3.0', 12, installed='1.2.0')
        listing = self.listing('--installed', '1.2.0')
        self.assertEqual((listing['pending'], listing['approved']), ([], None))
        self.assertTrue(listing['lastUpdate']['retryable'], listing)
        text = self.cli('release', 'updates', '--installed', '1.2.0',
                        '--installation', str(self.install)).stdout
        self.assertIn(f'approve-release --identity-digest {digest}', text)
        self.assertIn('The last update failed.', text)
        expired = json.loads(self.cli('release', 'updates', '--json', '--installed', '1.2.0',
                                      '--installation', str(self.install), now=T0 + 8 * DAY).stdout)
        self.assertFalse(expired['lastUpdate']['retryable'])
        self.start_console()
        self.assertTrue(self.console_summary_release()['lastUpdate']['retryable'])
        status, body = self.console_release('approve', approve)
        self.assertEqual(status, 200, body)
        with sqlite3.connect(self.state_home / 'agent-relay/release-notices.sqlite3') as db:
            first, second = [json.loads(r[0]) for r in db.execute(
                "SELECT detail_json FROM decisions WHERE action='approve' ORDER BY id")]
        self.assertIsNone(first)
        self.assertEqual(second['previousApproval']['state'], 'failed')
        self.assertNotEqual(second['previousApproval']['nonce'], body['nonce'])

        # A newer release replaces the failed one; switching back stays explicit.
        self.end_approval(digest, 'failed')
        self.release('1.4.0', 13, installed='1.2.0')
        listing = self.listing('--installed', '1.2.0')
        self.assertFalse(listing['lastUpdate']['retryable'])
        newer = self.pending(listing, '1.4.0')[0]
        self.approve_via_pty(newer['identityDigest'], '1.4.0', newer['commit'], now=T0)
        status, body = self.console_release('switch', approve)
        self.assertEqual(status, 200, body)

        for state in ('activated', 'skipped', 'superseded'):
            self.end_approval(digest, state)
            for action in ('approve', 'switch'):
                status, body = self.console_release(action, approve)
                self.assertNotEqual(status, 200, (state, action, body))

    def test_approval_of_a_release_installed_another_way_does_not_block_the_next(self):
        self.release('1.3.0', 12, installed='1.2.0')
        row = self.pending(self.listing('--installed', '1.2.0'))[0]
        self.approve_via_pty(row['identityDigest'], '1.3.0', row['commit'], now=T0)
        self.release('1.4.0', 13, installed='1.3.0')
        listing = self.listing('--installed', '1.3.0')
        self.assertIsNone(listing['approved'])
        newest = self.pending(listing, '1.4.0')[0]
        self.assertEqual(newest['state'], 'noticed')
        self.approve_via_pty(newest['identityDigest'], '1.4.0', newest['commit'], now=T0)

    def test_owner_service_checks_from_the_installed_version(self):
        self.set_feed(version='0.2.0', sequence=12, severity='routine',
                      category='feature', affected=[], now=T0)
        registry = self.root / 'agents.json'
        registry.write_text(json.dumps({'agents': []}))
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        env = self.env(AGENT_RELAY_TOKEN='fixture-owner-token',
                       AGENT_RELAY_PORT=str(port),
                       AGENT_RELAY_STATE_DIR=str(self.root / 'service-state'),
                       AGENT_RELAY_AGENTS_FILE=str(registry))
        proc = subprocess.Popen([str(BINARY), 'serve'], env=env,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        store = self.state_home / 'agent-relay/release-notices.sqlite3'
        outcome = None
        try:
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline and outcome != 'success':
                if proc.poll() is not None:
                    self.fail(f'service exited: {proc.stderr.read().decode()}')
                if store.exists():
                    try:
                        with sqlite3.connect(store) as db:
                            row = db.execute('SELECT outcome FROM checks').fetchone()
                            outcome = row and row[0]
                    except sqlite3.OperationalError:
                        pass
                time.sleep(0.05)
        finally:
            proc.terminate()
            proc.communicate(timeout=10)
        self.assertEqual(outcome, 'success')
        with sqlite3.connect(store) as db:
            self.assertEqual(db.execute('SELECT version FROM notices').fetchall(), [])

    def test_signed_discovery_notice_consent_lifecycle(self):
        # Concurrent manual checks: exactly one feed lookup, one notice.
        env = self.env(T0, AGENT_RELAY_RELEASE_FEED_DELAY_MS='1500')
        procs = [subprocess.Popen(
            [str(BINARY), 'release', 'updates', '--check', '--json',
             '--installed', '1.2.0', '--installation', str(self.install)],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            for _ in range(3)]
        outs = [p.communicate(timeout=60) for p in procs]
        log = self.access_log()
        self.assertEqual(log.count('lookup releases.json'), 1, log)
        self.assertNotIn('artifact ', log, 'no artifact bytes fetched before consent')
        listing = self.updates()
        rows = self.pending(listing, '1.3.0')
        self.assertEqual(len(rows), 1, listing)
        self.assertEqual(rows[0]['state'], 'noticed')
        self.assertTrue(rows[0]['visible'])
        digest13 = rows[0]['identityDigest']
        jitter = listing['jitterSeconds']
        self.assertTrue(0 <= jitter <= 3600)
        self.assertEqual(self.updates()['jitterSeconds'], jitter, 'jitter persisted')

        # Worker context is refused outright (no feed, no clock, no output).
        r = self.cli('release', 'updates', '--check', '--json', '--installed', '1.2.0',
                     '--installation', str(self.install), expect=None,
                     AGENT_RELAY_WORKER_TOKEN='worker')
        self.assertNotEqual(r.returncode, 0)
        self.assertIn('owner', r.stderr)

        # Snooze hides until expiry, then shows once again.
        self.cli('release', 'notice', '--action', 'snooze',
                 '--identity-digest', digest13, '--installation', str(self.install))
        self.assertFalse(self.pending(self.updates(now=T0 + 3600), '1.3.0')[0]['visible'])
        self.assertTrue(self.pending(self.updates(now=T0 + DAY + 1), '1.3.0')[0]['visible'])

        # Skip this version: never prompted again, still listed as skipped.
        self.cli('release', 'notice', '--action', 'skip',
                 '--identity-digest', digest13, '--installation', str(self.install),
                 now=T0 + DAY + 1)
        listing = self.updates(now=T0 + DAY + 1)
        self.assertEqual(self.pending(listing, '1.3.0'), [])
        self.assertIn('1.3.0', listing['skippedVersions'])

        # Disable switch blocks checks (no lookup), enable restores.
        self.cli('release', 'updates-disable', '--installation', str(self.install),
                 now=T0 + DAY + 1)
        before = self.access_log()
        outcome, _ = self.check(now=T0 + DAY + 2)
        self.assertEqual(outcome['outcome'], 'disabled')
        self.assertEqual(self.access_log(), before)
        self.cli('release', 'updates-enable', '--installation', str(self.install),
                 now=T0 + DAY + 2)

        # Offline/failure path records failure; listing still works.
        (self.feed / 'agent-relay-release-metadata.json').unlink()
        outcome, _ = self.check(now=T0 + DAY + 3)
        self.assertEqual(outcome['outcome'], 'failure')
        self.assertGreaterEqual(self.updates(now=T0 + DAY + 3)['failureCount'], 1)

        # v1.4.0 routine: discovered, approved by typed CLI answers over a PTY.
        self.set_feed(version='1.4.0', sequence=13, severity='routine',
                      category='feature', affected=[], now=T0 + DAY + 4)
        outcome, _ = self.check(now=T0 + DAY + 4)
        self.assertEqual(outcome['outcome'], 'success', outcome)
        listing = self.updates(now=T0 + DAY + 4)
        row14 = self.pending(listing, '1.4.0')[0]
        digest14 = row14['identityDigest']
        self.approve_via_pty(digest14, '1.4.0', row14['commit'], now=T0 + DAY + 4)
        listing = self.updates(now=T0 + DAY + 4)
        self.assertEqual(listing['approved']['identityDigest'], digest14)
        self.assertNotIn('artifact ', self.access_log(),
                         'approval itself must not fetch artifact bytes')

        # Console: summary shows the approval; mutations require CSRF+session.
        self.start_console(now=T0 + DAY + 4)
        rel = self.console_summary_release()
        self.assertEqual(rel['approved']['version'], '1.4.0')
        headers = {'Origin': self.console_origin, 'Cookie': self.console_cookie}
        status, _, _ = self.console_request('POST', '/api/console/v1/release/check',
                                             {}, headers)
        self.assertEqual(status, 403, 'missing CSRF must be refused')

        # Critical-security candidate affects the approved 1.4.0: hold it,
        # surface 1.6.0 immediately, require a new explicit decision.
        self.set_feed(version='1.6.0', sequence=15, severity='critical',
                      category='security', affected=['1.4.0'], now=T0 + DAY + 5)
        status, body = self.console_release('check', {})
        self.assertEqual(status, 200, body)
        listing = self.updates(now=T0 + DAY + 5)
        held = self.pending(listing, '1.4.0')
        self.assertEqual(held[0]['state'], 'held')
        self.assertEqual(held[0]['holdReason'], 'critical_security_affected')
        crit = self.pending(listing, '1.6.0')[0]
        self.assertTrue(crit['visible'], 'critical candidate surfaces immediately')
        self.assertIsNone(listing['approved'], 'held approval no longer authorizes')
        digest16 = crit['identityDigest']
        status, body = self.console_release(
            'approve', {'identityDigest': digest16, 'version': '1.6.0', 'confirm': True})
        self.assertEqual(status, 200, body)
        listing = self.updates(now=T0 + DAY + 5)
        self.assertEqual(listing['approved']['identityDigest'], digest16)
        self.assertEqual(self.pending(listing, '1.4.0'), [], 'unsafe approval superseded')

        # Newer routine 1.7.0 while 1.6.0 approved: deferred reminder, keep.
        self.set_feed(version='1.7.0', sequence=16, severity='routine',
                      category='maintenance', affected=[], now=T0 + DAY + 6)
        outcome, _ = self.check(now=T0 + DAY + 6)
        self.assertEqual(outcome['outcome'], 'success', outcome)
        listing = self.updates(now=T0 + DAY + 6)
        row17 = self.pending(listing, '1.7.0')[0]
        self.assertEqual(row17['state'], 'newer_available')
        self.assertTrue(row17['reminderDeferred'])
        self.assertEqual(row17['snoozeUntil'], T0 + DAY + 6 + DAY)
        self.assertEqual(listing['approved']['version'], '1.6.0', 'silence keeps approval')
        digest17 = row17['identityDigest']
        status, body = self.console_release('keep', {'identityDigest': digest17})
        self.assertEqual(status, 200, body)
        self.assertEqual(self.updates(now=T0 + DAY + 6)['approved']['identityDigest'], digest16)

        # Cancel 1.6.0: survives console restart.
        status, body = self.console_release('cancel', {'identityDigest': digest16})
        self.assertEqual(status, 200, body)
        self.stop_console()
        self.start_console(now=T0 + DAY + 6)
        rel = self.console_summary_release()
        self.assertIsNone(rel['approved'])
        self.assertEqual([p for p in rel['pending'] if p['version'] == '1.6.0'], [])
        self.assertIsNone(self.updates(now=T0 + DAY + 6)['approved'])

        # Approve 1.7.0, then switch to newer routine 1.8.0.
        status, body = self.console_release(
            'approve', {'identityDigest': digest17, 'version': '1.7.0', 'confirm': True})
        self.assertEqual(status, 200, body)
        self.set_feed(version='1.8.0', sequence=17, severity='routine',
                      category='feature', affected=[], now=T0 + DAY + 7)
        outcome, _ = self.check(now=T0 + DAY + 7)
        self.assertEqual(outcome['outcome'], 'success', outcome)
        row18 = self.pending(self.updates(now=T0 + DAY + 7), '1.8.0')[0]
        self.stop_console()
        self.start_console(now=T0 + DAY + 7)
        status, body = self.console_release(
            'switch', {'identityDigest': row18['identityDigest'],
                       'version': '1.8.0', 'confirm': True})
        self.assertEqual(status, 200, body)
        self.assertEqual(self.updates(now=T0 + DAY + 7)['approved']['version'], '1.8.0')
        self.stop_console()

        # Tampered envelope and wrong-key signature fail closed, store nothing.
        self.set_feed(version='1.9.0', sequence=18, severity='routine',
                      category='feature', affected=[], now=T0 + DAY + 8, tag='tampered')
        outcome, _ = self.check(now=T0 + DAY + 8)
        self.assertEqual(outcome['outcome'], 'failure')
        self.set_feed(version='1.9.0', sequence=18, severity='routine',
                      category='feature', affected=[], now=T0 + DAY + 8, seed='09' * 32)
        outcome, _ = self.check(now=T0 + DAY + 8)
        self.assertEqual(outcome['outcome'], 'failure')
        self.assertEqual(self.pending(self.updates(now=T0 + DAY + 8), '1.9.0'), [])

        # v1.10.0 is newer than v1.9.0 by semver, not lexicographic order.
        self.set_feed(version='1.10.0', sequence=19, severity='routine',
                      category='feature', affected=[], now=T0 + DAY + 9)
        outcome, _ = self.check(now=T0 + DAY + 9)
        self.assertEqual(outcome['outcome'], 'success', outcome)
        listing = self.updates(now=T0 + DAY + 9)
        self.assertEqual(len(self.pending(listing, '1.10.0')), 1)
        # A stale v1.9.0 afterwards is rejected by A freshness at fetch
        # time (highest known version is 1.10.0), and nothing is stored.
        self.set_feed(version='1.9.0', sequence=20, severity='routine',
                      category='feature', affected=[], now=T0 + DAY + 10)
        outcome, _ = self.check(now=T0 + DAY + 10)
        self.assertEqual(outcome['outcome'], 'failure', outcome)
        self.assertIn('older', outcome.get('error', ''))
        self.assertEqual(self.pending(self.updates(now=T0 + DAY + 10), '1.9.0'), [])

        # The human hint always reads the binary's default installation. Give
        # that installation a fresh, single-release fixture so earlier
        # explicit-installation commands cannot consume or compete for it.
        hint_at = T0 + DAY + 10
        self.set_feed(version='1.10.0', sequence=1, severity='routine',
                      category='feature', affected=[], now=hint_at)
        checked = self.cli('release', 'updates', '--check', '--json',
                           '--installed', '1.2.0', now=hint_at)
        outcome = json.loads(checked.stdout)
        self.assertEqual(outcome.get('outcome', outcome.get('checkOutcome')),
                         'success', outcome)
        default_listing = json.loads(self.cli(
            'release', 'updates', '--json', '--installed', '1.2.0',
            now=hint_at).stdout)
        self.assertEqual([n['version'] for n in default_listing['pending']], ['1.10.0'])

        # TTY hint only: pipes stay clean, the first eligible PTY claims it,
        # and a repeated PTY command stays silent. Omit --installation so the
        # command and maybe_hint() address the same default installation.
        piped = subprocess.run([str(BINARY), 'release', 'updates',
                                '--installed', '1.2.0'],
                               env=self.env(hint_at), capture_output=True,
                               text=True, timeout=60)
        self.assertEqual(piped.returncode, 0, piped.stderr)
        self.assertNotIn('Update available:', piped.stderr)

        def tty_updates():
            master, slave = pty.openpty()
            proc = subprocess.Popen([str(BINARY), 'release', 'updates',
                                     '--installed', '1.2.0'],
                                    env=self.env(hint_at), stdin=slave,
                                    stdout=subprocess.DEVNULL, stderr=slave)
            os.close(slave)
            out = b''
            try:
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    chunk = read_pty(master)
                    if chunk is None:
                        continue
                    if not chunk:
                        break
                    out += chunk
            finally:
                proc.wait(timeout=10)
                os.close(master)
            self.assertEqual(proc.returncode, 0, out.decode(errors='replace'))
            return out

        self.assertIn(b'Update available: 1.10.0', tty_updates())
        self.assertNotIn(b'Update available:', tty_updates())

    def approve_via_pty(self, digest, version, commit, now, installation=None):
        master, slave = pty.openpty()
        proc = subprocess.Popen(
            [str(BINARY), 'release', 'approve-release', '--installation',
             str(installation or self.install), '--identity-digest', digest],
            env=self.env(now), stdin=slave, stdout=slave, stderr=slave)
        os.close(slave)
        answers = iter([version, commit, 'approve'])
        out = b''
        pattern = re.compile(rb'Type the exact release version|Type the exact 40-character commit|Type the word approve')
        try:
            deadline = time.monotonic() + 30
            answered = 0
            while time.monotonic() < deadline:
                chunk = read_pty(master)
                if chunk is None:
                    continue
                if not chunk:
                    break
                out += chunk
                while pattern.search(out):
                    # count prompts seen; answer the next unanswered one
                    seen = len(pattern.findall(out))
                    if seen > answered:
                        os.write(master, (next(answers) + '\n').encode())
                        answered += 1
                    else:
                        break
        finally:
            proc.wait(timeout=10)
            os.close(master)
        self.assertEqual(proc.returncode, 0, out.decode(errors='replace'))
        self.assertIn(b'Consent recorded', out)
    # ---------- release download ----------
    PACKAGE = ('agent-relay', 'artifactd', 'LICENSE', 'README.txt',
               'install-native-service.sh', 'SHA256SUMS')

    def approve_package(self, approve=True, files=PACKAGE):
        """Publish a real archive and approve it for the binary's own installation,
        which is what `release download` and `prepare-native` act for."""
        stem = self.artifact_name.removesuffix('.tar.gz')
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode='w:gz') as archive:
            for name in files:
                info = tarfile.TarInfo(f'{stem}/{name}')
                data = f'fixture {name}'.encode()
                info.size = len(data)
                archive.addfile(info, io.BytesIO(data))
        self.artifact_bytes = buffer.getvalue()
        self.publish_artifact(self.artifact_bytes)
        payload = self.set_feed('1.3.0', 12, 'routine', 'feature', [], T0)
        self.here = BINARY.resolve().parent
        listing = json.loads(self.cli(
            'release', 'updates', '--check', '--json', '--installation', str(self.here)).stdout)
        digest = listing['pending'][0]['identityDigest']
        if approve:
            self.approve_via_pty(digest, '1.3.0', payload['commit'], T0, self.here)
        (self.feed / 'access.log').unlink()
        self.folder = self.state_home / 'agent-relay/downloads' / digest
        return digest

    def publish_artifact(self, data):
        (self.feed / self.artifact_name).write_bytes(data)
        (self.feed / self.artifact_name).chmod(0o600)

    def refused(self, reason, **extra):
        r = self.cli('release', 'download', expect=None, **extra)
        self.assertNotEqual(r.returncode, 0, r.stdout)
        self.assertIn(reason, r.stderr)

    def kept_files(self):
        downloads = self.state_home / 'agent-relay/downloads'
        return sorted(p.name for p in downloads.rglob('*') if p.is_file())

    def test_download_keeps_the_approved_package_once(self):
        digest = self.approve_package()
        first = json.loads(self.cli('release', 'download').stdout)
        archive, package = self.folder / self.artifact_name, Path(first['package'])
        self.assertEqual((first['downloaded'], first['identityDigest'], first['tag']),
                         (True, digest, 'v1.3.0'))
        self.assertEqual(archive.read_bytes(), self.artifact_bytes)
        self.assertEqual(package.parent, self.folder)  # prepare-native reads the archive beside it
        self.assertEqual(sorted(p.name for p in package.iterdir()), sorted(self.PACKAGE))
        self.assertEqual((package / 'LICENSE').read_bytes(), b'fixture LICENSE')
        for path, mode in ((self.folder.parent, 0o700), (self.folder, 0o700), (package, 0o700),
                           (archive, 0o600), (package / 'LICENSE', 0o600),
                           (package / 'agent-relay', 0o700)):
            self.assertEqual(path.stat().st_mode & 0o777, mode, path)
        self.assertEqual(first['next'],
                         f"'{BINARY}' release prepare-native --tag 'v1.3.0' "
                         f"--package '{package}'")

        second = json.loads(self.cli('release', 'download').stdout)
        self.assertFalse(second['downloaded'])
        self.assertEqual(self.access_log().count('artifact '), 1)

    def test_download_accepts_a_package_from_before_artifactd(self):
        files = [name for name in self.PACKAGE if name != 'artifactd']
        self.approve_package(files=files)
        package = Path(json.loads(self.cli('release', 'download').stdout)['package'])
        self.assertEqual(sorted(p.name for p in package.iterdir()), sorted(files))

    def test_a_killed_download_does_not_stop_the_next_one(self):
        self.approve_package()
        archive = Path(json.loads(self.cli('release', 'download').stdout)['artifact'])
        archive.rename(archive.with_name(archive.name + '.partial'))
        self.assertTrue(json.loads(self.cli('release', 'download').stdout)['downloaded'])
        self.assertEqual(archive.read_bytes(), self.artifact_bytes)

    def test_download_needs_a_current_approval(self):
        digest = self.approve_package(approve=False)  # noticed is not approved
        self.refused('not_approved')
        self.assertEqual(self.access_log(), '')
        self.approve_via_pty(digest, '1.3.0',
                             hashlib.sha256(b'commit-1.3.0').hexdigest()[:40], T0, self.here)
        self.cli('release', 'notice', '--action', 'cancel', '--identity-digest', digest,
                 '--installation', str(self.here))
        self.refused('not_approved')
        self.assertEqual(self.access_log(), '')
        self.assertEqual(self.kept_files(), [])

    def test_download_refuses_bytes_that_are_not_the_signed_ones(self):
        self.approve_package()
        good = self.artifact_bytes
        for data, reason in ((good[:-1] + bytes([good[-1] ^ 1]), 'sha256 does not match'),
                             (good + b'x', 'larger than signed'),
                             (good[:-1], 'size does not match')):
            self.publish_artifact(data)
            self.refused(reason)
            self.assertEqual(self.kept_files(), [], reason)
        self.publish_artifact(good)
        self.cli('release', 'download')

    def test_download_checks_free_space_before_reading(self):
        self.declared_size = 2 ** 50
        self.approve_package()
        self.refused('insufficient_space_for_download')
        self.assertNotIn('artifact ', self.access_log())

    def test_download_refuses_metadata_that_changed_after_approval(self):
        self.approve_package()
        self.set_feed('1.3.0', 13, 'important', 'feature', [], T0)
        self.refused('identity_changed')
        self.assertNotIn('artifact ', self.access_log())

    def test_download_refuses_metadata_for_another_platform(self):
        self.approve_package()
        self.platform = 'linux-x86_64' if self.platform != 'linux-x86_64' else 'linux-aarch64'
        self.artifact_name = 'agent-relay-native-linux-{}.tar.gz'.format(
            'x86_64' if self.platform == 'linux-x86_64' else 'arm64')
        self.publish_artifact(self.artifact_bytes)
        self.set_feed('1.3.0', 13, 'routine', 'feature', [], T0)
        self.refused('not in the signed metadata for this host')
        self.assertNotIn('artifact ', self.access_log())

    def test_download_is_for_the_owner_only(self):
        self.approve_package()
        for name in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN',
                     'AGENT_RELAY_PARENT_TASK_ID'):
            self.refused('only to the relay owner', **{name: 'x'})
        self.assertEqual(self.access_log(), '')

    def test_approval_cancelled_during_the_download_keeps_nothing(self):
        digest = self.approve_package()
        proc = subprocess.Popen(
            [str(BINARY), 'release', 'download'], stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True,
            env=self.env(AGENT_RELAY_RELEASE_FEED_DELAY_MS='4000'))
        try:
            deadline = time.monotonic() + 30
            while 'artifact ' not in self.access_log():
                self.assertLess(time.monotonic(), deadline, 'download never read the artifact')
                time.sleep(0.05)
            self.cli('release', 'notice', '--action', 'cancel', '--identity-digest', digest,
                     '--installation', str(self.here))
            out, err = proc.communicate(timeout=30)
        finally:
            proc.kill()
            proc.wait()
        self.assertNotEqual(proc.returncode, 0, out)
        self.assertIn('not_approved', err)
        self.assertEqual(self.kept_files(), [])

    def test_install_downloads_then_stops_where_prepare_native_refuses(self):
        r = self.cli('release', 'install', expect=None)
        self.assertIn('Nothing was installed', r.stderr)
        self.approve_package()
        # No native service is installed here, so prepare-native refuses.
        r = self.cli('release', 'install', expect=None)
        self.assertNotEqual(r.returncode, 0, r.stdout)
        self.assertIn('The release is downloaded and no executable was swapped', r.stderr)
        self.assertIn(f"'{BINARY}' release prepare-native --tag 'v1.3.0'", r.stderr)
        self.assertEqual((self.folder / self.artifact_name).read_bytes(), self.artifact_bytes)
        self.assertFalse((self.state_home / 'agent-relay/update').exists())
        r = self.cli('release', 'install', expect=None, AGENT_RELAY_WORKER_TOKEN='x')
        self.assertIn('only to the relay owner', r.stderr)


if __name__ == '__main__':
    unittest.main(verbosity=2)
