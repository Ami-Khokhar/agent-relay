#!/usr/bin/env python3
"""Publisher checks: metadata comes from packaged bytes and verifies independently."""
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]
SCRIPT = ROOT / 'scripts/publish-signed-release.sh'
SEED = '11' * 32


class SignedPublish(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name).resolve()
        self.archive = self.root / 'agent-relay-linux-x86_64.tar.gz'
        self.manifest = self.root / 'agent-relay-manifest.json'
        self.archive.write_bytes(b'packaged native bytes')
        self.manifest.write_text(json.dumps({'schema': 'agent-relay.update/v1', 'files': []}))
        self.key = self.root / 'signing.seed'
        self.key.write_text(SEED)
        self.key.chmod(0o600)
        self.out = self.root / 'out'
        self.out.mkdir()

    def tearDown(self):
        self.tmp.cleanup()

    def publish(self, **extra):
        cmd = [str(SCRIPT), '--archive', str(self.archive), '--manifest', str(self.manifest),
               '--version', '1.4.0', '--commit', 'a' * 40, '--platform', 'linux-x86_64',
               '--sequence', '3', '--key-file', str(self.key), '--key-id', 'test-publish-1',
               '--output-dir', str(self.out), '--data-schema', '1', '--reads', '1']
        env = os.environ.copy()
        env['CARGO_TARGET_DIR'] = str(ROOT / 'rust/relay/target')
        return subprocess.run(cmd, capture_output=True, text=True, timeout=180, env=env, **extra)

    def test_publish_hashes_packaged_bytes_and_verifies_before_output(self):
        result = self.publish()
        self.assertEqual(result.returncode, 0, result.stderr)
        envelope = json.loads((self.out / 'agent-relay-release-metadata.json').read_text())
        payload = envelope['payload']
        self.assertEqual(payload['version'], '1.4.0')
        self.assertEqual(payload['platform'], 'linux-x86_64')
        self.assertEqual(payload['dataSchema'], 1)
        self.assertEqual(payload['readsDataSchemas'], [1])
        self.assertEqual(payload['artifact']['sha256'], hashlib.sha256(self.archive.read_bytes()).hexdigest())
        self.assertEqual(payload['artifact']['size'], self.archive.stat().st_size)
        self.assertEqual(payload['manifest']['sha256'], hashlib.sha256(self.manifest.read_bytes()).hexdigest())
        self.assertEqual(envelope['signatures'][0]['keyId'], 'test-publish-1')
        self.assertNotIn(SEED, result.stdout + result.stderr)
        self.assertNotIn(SEED, (self.out / 'agent-relay-release-metadata.json').read_text())

    def test_altered_archive_fails_independent_verify(self):
        self.assertEqual(self.publish().returncode, 0)
        self.archive.write_bytes(b'altered packaged bytes')
        verify = ROOT / 'rust/relay/target/debug/examples/release_metadata_verify'
        result = subprocess.run(
            [str(verify), '--envelope', str(self.out / 'agent-relay-release-metadata.json'),
             '--trust', str(self.out / 'agent-relay-release-trust.json'),
             '--archive', str(self.archive), '--manifest', str(self.manifest)],
            capture_output=True, text=True, timeout=30)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('artifact digest does not match packaged bytes', result.stderr)

    def test_repo_key_and_empty_trust_are_refused(self):
        inside = ROOT / 'rust/relay/target' / 'should-not-sign.seed'
        inside.write_text(SEED)
        inside.chmod(0o600)
        try:
            refused = subprocess.run(
                [str(SCRIPT), '--archive', str(self.archive), '--manifest', str(self.manifest),
                 '--version', '1.4.0', '--commit', 'a' * 40, '--platform', 'linux-x86_64',
                 '--sequence', '3', '--key-file', str(inside), '--key-id', 'test-publish-1',
                 '--output-dir', str(self.out)],
                capture_output=True, text=True, timeout=30)
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn('inside the repository', refused.stderr)
        finally:
            inside.unlink(missing_ok=True)
        empty = self.root / 'empty-trust.json'
        empty.write_text(json.dumps({'schema': 'agent-relay.release-trust/v1', 'keys': []}))
        envelope = self.root / 'envelope.json'
        envelope.write_text('{}')
        verify = ROOT / 'rust/relay/target/debug/examples/release_metadata_verify'
        if not verify.exists():
            subprocess.run(['cargo', 'build', '--locked', '--manifest-path',
                            str(ROOT / 'rust/relay/Cargo.toml'), '--example',
                            'release_metadata_verify'], check=True, timeout=180, capture_output=True)
        result = subprocess.run(
            [str(verify), '--envelope', str(envelope), '--trust', str(empty),
             '--archive', str(self.archive), '--manifest', str(self.manifest)],
            capture_output=True, text=True, timeout=30)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('no trusted release keys configured', result.stderr)
        self.assertEqual(stat.S_IMODE(self.key.stat().st_mode), 0o600)


if __name__ == '__main__':
    unittest.main(verbosity=2)
