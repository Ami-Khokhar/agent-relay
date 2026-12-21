"""Build and inspect a disposable native archive without installing it."""
import hashlib
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]
BUILDER = ROOT / 'scripts/package-native.sh'


class NativePackage(unittest.TestCase):
    def test_debug_archive_checksums_and_python_free_smoke(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / 'output'
            proc = subprocess.run([str(BUILDER), '--debug', '--output-dir', str(output)],
                                  cwd=ROOT, text=True, capture_output=True, timeout=300)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            archives = list(output.glob('*.tar.gz'))
            self.assertEqual(len(archives), 1)
            archive = archives[0]
            digest, filename = archive.with_name(archive.name + '.sha256').read_text().split()
            self.assertEqual(filename, archive.name)
            self.assertEqual(digest, hashlib.sha256(archive.read_bytes()).hexdigest())
            with tarfile.open(archive, 'r:gz') as tar:
                members = tar.getmembers()
                top = archive.name.removesuffix('.tar.gz')
                self.assertEqual({m.name for m in members},
                                 {top, *(top + '/' + name for name in ('agent-relay', 'LICENSE', 'README.txt', 'SHA256SUMS'))})
                self.assertTrue(all(m.isdir() or m.isfile() for m in members))
                checksums = tar.extractfile(top + '/SHA256SUMS').read().decode().splitlines()
                self.assertEqual({line.split()[1] for line in checksums}, {'agent-relay', 'LICENSE', 'README.txt'})
                for line in checksums:
                    expected, name = line.split()
                    self.assertEqual(expected, hashlib.sha256(tar.extractfile(top + '/' + name).read()).hexdigest())
                extracted = Path(tmp) / 'extracted'
                extracted.mkdir()
                tar.extractall(extracted, filter='data')
            binary = extracted / top / 'agent-relay'
            empty_path = Path(tmp) / 'empty-path'
            empty_path.mkdir()
            env = dict(os.environ, PATH=str(empty_path))
            result = subprocess.run([str(binary), '--help'], env=env, capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('agent-relay', result.stdout)
            self.assertNotEqual(subprocess.run([str(BUILDER), '--debug', '--output-dir', str(output)],
                                              cwd=ROOT, capture_output=True, timeout=20).returncode, 0)


if __name__ == '__main__':
    unittest.main()
