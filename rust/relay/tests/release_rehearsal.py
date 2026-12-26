#!/usr/bin/env python3
"""End-to-end signed publishing and discovery rehearsal with isolated test keys.

Uses a controlled local feed and debug binaries. Production trust stays empty.
Never targets a real user service.
"""
import hashlib
import json
import os
from pathlib import Path
import pty
import subprocess
import sys
import tarfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from native_update import NativeFixture, write_private  # noqa: E402
import release_updates as release_updates_mod  # noqa: E402
from release_updates import BINARY, EXAMPLE, ROOT  # noqa: E402

PUBLISH = ROOT / 'scripts/publish-signed-release.sh'
REHEARSAL_SEED = '11' * 32


class ReleaseRehearsal(unittest.TestCase):
    def setUp(self):
        self.fx = release_updates_mod.ReleaseUpdates()
        self.fx.setUp()

    def tearDown(self):
        self.fx.tearDown()

    def publish_feed(self, version, sequence, seed=REHEARSAL_SEED):
        archive = self.fx.root / self.fx.artifact_name
        archive.write_bytes(self.fx.artifact_bytes)
        payload = self.fx.payload(version, sequence, 'routine', 'feature', [], int(time.time()))
        manifest = self.fx.root / 'agent-relay-manifest.json'
        manifest.write_bytes(json.dumps({
            'schema': 'agent-relay.update/v1',
            'repository': 'Ami-Khokhar/agent-relay',
            'version': f'v{version}', 'tag': f'v{version}',
            'commit': payload['commit'],
            'files': [{'path': 'src/main.rs', 'mode': '100644', 'sha256': 'd' * 64}],
        }).encode())
        key = self.fx.root / 'rehearsal.seed'
        key.write_text(seed)
        key.chmod(0o600)
        out = self.fx.root / f'published-{version}-{sequence}'
        if out.exists():
            for child in out.iterdir():
                child.unlink()
        else:
            out.mkdir()
        env = os.environ.copy()
        env['CARGO_TARGET_DIR'] = str(ROOT / 'rust/relay/target')
        result = subprocess.run(
            [str(PUBLISH), '--archive', str(archive), '--manifest', str(manifest),
             '--version', version, '--commit', payload['commit'],
             '--platform', self.fx.platform, '--sequence', str(sequence),
             '--key-file', str(key), '--key-id', 'rehearsal-1',
             '--output-dir', str(out), '--data-schema', '1', '--reads', '1'],
            capture_output=True, text=True, timeout=180, env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        envelope = (out / 'agent-relay-release-metadata.json').read_text()
        trust = (out / 'agent-relay-release-trust.json').read_text()
        (self.fx.feed / 'agent-relay-release-metadata.json').write_text(envelope)
        (self.fx.feed / 'agent-relay-release-metadata.json').chmod(0o600)
        (self.fx.feed / archive.name).write_bytes(archive.read_bytes())
        (self.fx.feed / archive.name).chmod(0o600)
        listing = [{'tag_name': f'v{version}', 'assets': [
            {'name': 'agent-relay-release-metadata.json', 'id': 1},
            {'name': archive.name, 'id': 2}]}]
        (self.fx.feed / 'releases.json').write_text(json.dumps(listing))
        (self.fx.feed / 'releases.json').chmod(0o600)
        self.fx.trust.write_text(trust)
        self.fx.trust.chmod(0o600)
        log = self.fx.feed / 'access.log'
        if log.exists():
            log.unlink()
        return json.loads(envelope)

    def check_now(self):
        now = int(time.time())
        return self.fx.check(now)

    def test_publish_discover_reject_and_keep_artifacts_private_until_consent(self):
        envelope = self.publish_feed('1.4.0', 30)
        self.assertEqual(envelope['payload']['artifact']['sha256'],
                         hashlib.sha256(self.fx.artifact_bytes).hexdigest())
        data, result = self.check_now()
        self.assertEqual(data.get('outcome', data.get('checkOutcome')), 'success', result.stdout + result.stderr)
        self.assertEqual(len(self.fx.pending(self.fx.updates(int(time.time())), '1.4.0')), 1)
        self.assertNotIn('artifact ', self.fx.access_log())

        self.publish_feed('1.4.1', 31, seed='22' * 32)
        # Restore the original trust so the new envelope is signed by the wrong key.
        self.publish_feed('1.4.0', 30)
        self.publish_feed('1.4.1', 31, seed='22' * 32)
        original_trust = self.fx.root / 'published' / 'agent-relay-release-trust.json'
        # publish_feed overwrote trust with the wrong key; put the first key back.
        first = subprocess.run(
            [str(ROOT / 'rust/relay/target/debug/examples/release_metadata_fixture'),
             str(self.fx.root / 'payload.json'), REHEARSAL_SEED],
            capture_output=True, text=True, timeout=60)
        # Simpler: rewrite trust from a known-good publish of 1.4.0, then replace envelope.
        self.publish_feed('1.4.0', 30)
        good_trust = self.fx.trust.read_text()
        self.publish_feed('1.4.1', 31, seed='22' * 32)
        self.fx.trust.write_text(good_trust)
        self.fx.trust.chmod(0o600)
        wrong, wrong_result = self.check_now()
        self.assertNotEqual(wrong.get('outcome', wrong.get('checkOutcome')), 'success',
                            wrong_result.stdout + wrong_result.stderr)
        self.assertNotIn('artifact ', self.fx.access_log())

        self.publish_feed('1.4.2', 32)
        env = json.loads((self.fx.feed / 'agent-relay-release-metadata.json').read_text())
        env['payload']['notes'] = 'altered after signing'
        (self.fx.feed / 'agent-relay-release-metadata.json').write_text(json.dumps(env))
        (self.fx.feed / 'agent-relay-release-metadata.json').chmod(0o600)
        altered, _ = self.check_now()
        self.assertNotEqual(altered.get('outcome', altered.get('checkOutcome')), 'success')

        self.publish_feed('1.4.3', 20)
        stale, _ = self.check_now()
        self.assertNotEqual(stale.get('outcome', stale.get('checkOutcome')), 'success')
        self.assertNotIn('artifact ', self.fx.access_log())

        self.publish_feed('1.5.0', 40)
        discovered, _ = self.check_now()
        self.assertEqual(discovered.get('outcome', discovered.get('checkOutcome')), 'success')
        digest = self.fx.pending(self.fx.updates(int(time.time())), '1.5.0')[0]['identityDigest']
        cancel = self.fx.cli('release', 'notice', '--action', 'cancel',
                             '--identity-digest', digest, '--installation', str(self.fx.install),
                             now=int(time.time()))
        self.assertEqual(cancel.returncode, 0, cancel.stderr)
        self.assertEqual(self.fx.pending(self.fx.updates(int(time.time())), '1.5.0'), [])
        self.assertNotIn('artifact ', self.fx.access_log())

    def approve_signed_candidate(self, fixture, version):
        check = subprocess.run(
            [str(fixture.installed), 'release', 'updates', '--check', '--json',
             '--installed', '1.2.0'],
            env=fixture.env, capture_output=True, text=True, timeout=60)
        self.assertEqual(check.returncode, 0, check.stderr)
        listing = json.loads(check.stdout)
        digest = listing['pending'][0]['identityDigest']
        master, slave = pty.openpty()
        proc = subprocess.Popen(
            [str(fixture.installed), 'release', 'approve-release', '--identity-digest', digest],
            env=fixture.env, stdin=slave, stdout=slave, stderr=slave)
        os.close(slave)
        answers = iter([version, fixture.target_commit, 'approve'])
        out_buf = b''
        try:
            deadline = time.monotonic() + 20
            answered = 0
            while time.monotonic() < deadline and answered < 3:
                ready, _, _ = __import__('select').select([master], [], [], 0.2)
                if not ready:
                    continue
                try:
                    chunk = os.read(master, 4096)
                except OSError:
                    break
                if not chunk:
                    break
                out_buf += chunk
                if b'Type the exact' in chunk or b'Type the word approve' in chunk:
                    os.write(master, (next(answers) + '\n').encode())
                    answered += 1
        finally:
            proc.wait(timeout=10)
            os.close(master)
        self.assertEqual(proc.returncode, 0, out_buf.decode(errors='replace'))

    def publish_native_candidate(self, fixture, version, sequence):
        fixture.write_release(f'v{version}')
        archive = fixture.root / f'agent-relay-native-{fixture.platform}-{fixture.arch}.tar.gz'
        with tarfile.open(archive, 'w:gz') as tar:
            tar.add(fixture.candidate_package, arcname=fixture.candidate_package.name)
        archive.chmod(0o600)
        manifest = fixture.root / 'agent-relay-manifest.json'
        manifest.write_bytes((fixture.root / 'manifest.json').read_bytes())
        manifest.chmod(0o600)
        key = fixture.root / 'rehearsal.seed'
        key.write_text(REHEARSAL_SEED)
        key.chmod(0o600)
        out = fixture.root / 'published-native'
        out.mkdir()
        env = os.environ.copy()
        env['CARGO_TARGET_DIR'] = str(ROOT / 'rust/relay/target')
        result = subprocess.run(
            [str(PUBLISH), '--archive', str(archive), '--manifest', str(manifest),
             '--version', version, '--commit', fixture.target_commit,
             '--platform', f'{fixture.platform}-{"x86_64" if fixture.arch == "x86_64" else "aarch64"}',
             '--sequence', str(sequence), '--key-file', str(key), '--key-id', 'rehearsal-1',
             '--output-dir', str(out), '--data-schema', '1', '--reads', '1'],
            capture_output=True, text=True, timeout=180, env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        envelope = json.loads((out / 'agent-relay-release-metadata.json').read_text())
        self.assertEqual(envelope['payload']['artifact']['name'], archive.name)
        self.assertEqual(envelope['payload']['artifact']['sha256'],
                         hashlib.sha256(archive.read_bytes()).hexdigest())
        feed = fixture.root / 'feed'
        feed.mkdir(mode=0o700)
        write_private(feed / 'agent-relay-release-metadata.json',
                      (out / 'agent-relay-release-metadata.json').read_bytes())
        write_private(feed / 'releases.json', json.dumps([{'tag_name': f'v{version}', 'assets': [
            {'name': 'agent-relay-release-metadata.json', 'id': 1},
            {'name': archive.name, 'id': 2}]}]))
        write_private(feed / archive.name, archive.read_bytes())
        trust = fixture.root / 'trust.json'
        write_private(trust, (out / 'agent-relay-release-trust.json').read_bytes())
        fixture.env.update(AGENT_RELAY_RELEASE_TRUST_FILE=str(trust),
                           AGENT_RELAY_RELEASE_FEED_DIR=str(feed))
        return feed

    def test_native_upgrade_busy_deferral_and_recovery(self):
        previous = ROOT / 'rust/relay/target/debug/agent-relay'
        self.assertTrue(previous.exists())
        target_bytes = previous.read_bytes() + b'\n# rehearsal target build\n'
        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            fixture = NativeFixture(self, root, previous.read_bytes(), target_bytes)
            write_private(fixture.agents, json.dumps({'agents': [
                {'id': 'echo', 'type': 'command', 'command': '/bin/echo'},
                {'id': 'sleep', 'type': 'command', 'command': '/bin/sleep'},
            ]}))
            try:
                fixture.install()
                prior = fixture.wait_ready()
                feed = self.publish_native_candidate(fixture, '1.2.3', 50)
                discovered = subprocess.run(
                    [str(fixture.installed), 'release', 'updates', '--check', '--json',
                     '--installed', '1.2.0'],
                    env=fixture.env, capture_output=True, text=True, timeout=60)
                self.assertEqual(discovered.returncode, 0, discovered.stderr)
                self.assertEqual(len(json.loads(discovered.stdout)['pending']), 1)
                log = feed / 'access.log'
                self.assertNotIn('artifact ', log.read_text() if log.exists() else '')
                self.approve_signed_candidate(fixture, '1.2.3')
                busy = fixture.request('POST', '/v1/tasks',
                                       {'agentId': 'sleep', 'input': '150'})
                self.assertIn(busy[0], (200, 202), busy)
                time.sleep(0.2)
                running = fixture.request('GET', '/v1/tasks/' + busy[1]['id'])[1]
                self.assertIn(running.get('status'), ('queued', 'running'), running)
                deferred = fixture.cli(*fixture.prepare_args('v1.2.3'), '--wait-seconds', '2', check=None)
                self.assertNotEqual(deferred.returncode, 0, deferred.stdout + deferred.stderr)
                self.assertIn('deferred', (deferred.stdout + deferred.stderr).lower())
                fixture.request('DELETE', '/v1/tasks/' + busy[1]['id'])
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    status = fixture.request('GET', '/v1/tasks/' + busy[1]['id'])[1].get('status')
                    if status in ('completed', 'cancelled', 'failed', 'interrupted'):
                        break
                    time.sleep(0.05)
                transaction = fixture.prepare('v1.2.3')
                recovered = fixture.cli('release', 'recover-native', transaction,
                                        '--wait-seconds', '5', check=0)
                self.assertEqual(json.loads(recovered.stdout)['phase'], 'rolled_back')
                self.assertEqual(fixture.wait_ready(prior), prior)
                transaction = fixture.prepare('v1.2.3')
                applied = fixture.cli('release', 'apply-native', '--transaction-id', transaction,
                                      '--wait-seconds', '5', check=0)
                self.assertEqual(json.loads(applied.stdout)['phase'], 'activated')
                self.assertEqual(fixture.installed.read_bytes(), target_bytes)
            finally:
                fixture.cleanup()


if __name__ == '__main__':
    if not BINARY.exists():
        subprocess.run(['cargo', 'build', '--locked', '--manifest-path',
                        str(ROOT / 'rust/relay/Cargo.toml')], check=True, timeout=1200)
    if not EXAMPLE.exists():
        subprocess.run(['cargo', 'build', '--locked', '--manifest-path',
                        str(ROOT / 'rust/relay/Cargo.toml'), '--example',
                        'release_metadata_fixture'], check=True, timeout=1200)
    unittest.main(verbosity=2)
