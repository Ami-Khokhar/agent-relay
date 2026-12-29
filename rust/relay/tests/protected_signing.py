#!/usr/bin/env python3
"""Exercise the protected signing entrypoint with disposable public trust and keys."""
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]
SCRIPT = ROOT / 'scripts/protected-sign-release.py'
SEED = '11' * 32
PUBLIC = 'd04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c9778737'
FILES = {'agent-relay': (b'agent', 0o755), 'artifactd': (b'artifact', 0o755),
         'LICENSE': (b'license', 0o644), 'README.txt': (b'readme', 0o644),
         'install-native-service.sh': (b'script', 0o755)}


class ProtectedSigning(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.archive = self.root / 'agent-relay-native-linux-x86_64.tar.gz'
        self.manifest = self.root / 'agent-relay-manifest.json'
        self.key = self.root / 'key'
        self.key.write_text(SEED)
        self.key.chmod(0o600)
        self.trust = self.root / 'trust.json'
        self.trust.write_text(json.dumps({'schema': 'agent-relay.release-trust/v1', 'keys': [
            {'keyId': 'fixture', 'algorithm': 'ed25519', 'publicKey': PUBLIC}]}))
        self.trust.chmod(0o600)
        self.out = self.root / 'out'
        self.out.mkdir()
        self.package()

    def package(self, alter=False, mismatch=False, modes=None):
        files = {name: (data, (modes or {}).get(name, mode)) for name, (data, mode) in FILES.items()}
        sums = ''.join(f'{hashlib.sha256(data).hexdigest()}  {name}\n' for name, (data, _) in files.items()).encode()
        files['SHA256SUMS'] = (sums, 0o644)
        entries = [{'path': 'native/linux-x86_64/' + name,
                    'mode': '100755' if mode & 0o111 else '100644',
                    'sha256': hashlib.sha256(data).hexdigest()} for name, (data, mode) in files.items()]
        if mismatch:
            entries[0]['sha256'] = '0' * 64
        self.manifest.write_text(json.dumps({'schema': 'agent-relay.update/v1',
            'repository': 'Ami-Khokhar/agent-relay', 'version': 'v1.4.0', 'tag': 'v1.4.0',
            'commit': 'a' * 40, 'files': entries}))
        if alter:
            files['agent-relay'] = (b'changed', 0o755)
        with tarfile.open(self.archive, 'w:gz') as tar:
            for name, (data, mode) in files.items():
                info = tarfile.TarInfo('agent-relay-native-linux-x86_64/' + name)
                info.size, info.mode = len(data), mode
                tar.addfile(info, io.BytesIO(data))

    def run_job(self, extra=()):
        env = dict(os.environ, CARGO_TARGET_DIR=os.environ.get('CARGO_TARGET_DIR', str(ROOT / 'rust/relay/target')))
        cmd = [str(SCRIPT), '--archive', str(self.archive), '--manifest', str(self.manifest),
               '--version', '1.4.0', '--commit', 'a' * 40, '--platform', 'linux-x86_64',
               '--sequence', '3', '--key-file', str(self.key), '--key-id', 'fixture',
               '--output-dir', str(self.out), *extra]
        return subprocess.run(cmd, capture_output=True, text=True, env=env, timeout=240)

    def test_requires_independent_trust_and_checks_signed_final_bytes(self):
        refused = self.run_job()
        self.assertNotEqual(refused.returncode, 0)
        self.assertEqual(list(self.out.iterdir()), [])
        result = self.run_job(('--trust-file', str(self.trust)))
        self.assertEqual(result.returncode, 0, result.stderr)
        envelope = json.loads((self.out / 'agent-relay-release-metadata.json').read_text())
        self.assertEqual(envelope['payload']['commit'], 'a' * 40)
        self.assertEqual(envelope['payload']['artifact']['sha256'], hashlib.sha256((self.out / self.archive.name).read_bytes()).hexdigest())
        self.assertEqual((self.out / self.manifest.name).read_bytes(), self.manifest.read_bytes())
        self.assertNotIn(SEED, result.stdout + result.stderr)

    def test_rejects_wrong_trust_and_changed_package_without_outputs(self):
        self.trust.write_text(self.trust.read_text().replace(PUBLIC, '58' + '66' * 31))
        result = self.run_job(('--trust-file', str(self.trust)))
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(list(self.out.iterdir()), [])
        self.package(alter=True)
        result = self.run_job(('--trust-file', str(self.trust)))
        self.assertIn('does not match manifest', result.stderr)
        self.assertEqual(list(self.out.iterdir()), [])

    def test_owner_permissions_are_required_but_private_modes_are_valid(self):
        self.package(modes={'agent-relay': 0o001})
        result = self.run_job(('--trust-file', str(self.trust)))
        self.assertIn('owner access', result.stderr)
        self.package(modes={'LICENSE': 0o000})
        result = self.run_job(('--trust-file', str(self.trust)))
        self.assertIn('owner access', result.stderr)
        self.package(modes={name: (0o700 if mode == 0o755 else 0o600)
                            for name, (_, mode) in FILES.items()})
        result = self.run_job(('--trust-file', str(self.trust)))
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_rejects_wrong_release_identity_and_missing_inventory(self):
        data = json.loads(self.manifest.read_text())
        data['commit'] = 'b' * 40
        self.manifest.write_text(json.dumps(data))
        result = self.run_job(('--trust-file', str(self.trust)))
        self.assertIn('identity', result.stderr)
        self.package()
        data = json.loads(self.manifest.read_text())
        data['files'].pop()
        self.manifest.write_text(json.dumps(data))
        result = self.run_job(('--trust-file', str(self.trust)))
        self.assertIn('incomplete', result.stderr)
        self.assertEqual(list(self.out.iterdir()), [])


if __name__ == '__main__':
    unittest.main()
