"""Build and inspect a disposable native archive without installing it."""
import hashlib
import os
from pathlib import Path
import subprocess
import shutil
import stat
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]
BUILDER = ROOT / 'scripts/package-native.sh'


class NativePackage(unittest.TestCase):
    def test_configured_target_cannot_select_stale_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            crate = root / 'rust/relay'
            (crate / 'src').mkdir(parents=True)
            (root / 'scripts').mkdir()
            shutil.copy2(BUILDER, root / 'scripts/package-native.sh')
            shutil.copy2(ROOT / 'scripts/install-native-service.sh', root / 'scripts/install-native-service.sh')
            (root / 'LICENSE').write_text('fixture license\n')
            (crate / 'Cargo.toml').write_text(
                '[package]\nname="agent-relay"\nversion="0.1.0"\nedition="2021"\n')
            (crate / 'Cargo.lock').write_text(
                'version = 4\n\n[[package]]\nname = "agent-relay"\nversion = "0.1.0"\n')
            (crate / 'src/main.rs').write_text('fn main() { println!("fresh host binary"); }\n')
            service = root / 'rust'
            (service / 'src').mkdir()
            (service / 'Cargo.toml').write_text(
                '[package]\nname="artifactd"\nversion="0.1.0"\nedition="2021"\n')
            (service / 'Cargo.lock').write_text(
                'version = 4\n\n[[package]]\nname = "artifactd"\nversion = "0.1.0"\n')
            (service / 'src/main.rs').write_text('fn main() { println!("fresh service binary"); }\n')
            config = crate / '.cargo/config.toml'
            config.parent.mkdir()
            config.write_text('[build]\ntarget = "invalid-config-target"\ntarget-dir = "wrong-target"\n')
            for shared in (False, True):
                target = root / 'shared' if shared else crate / 'target'
                stale = target / 'debug/agent-relay'
                stale.parent.mkdir(parents=True, exist_ok=True)
                stale.write_text('#!/bin/sh\necho stale\n')
                stale.chmod(0o755)
                env = os.environ.copy()
                env.pop('CARGO_BUILD_TARGET', None)
                env.pop('CARGO_TARGET_DIR', None)
                if shared:
                    env['CARGO_TARGET_DIR'] = str(target)
                output = root / ('shared-output' if shared else 'default-output')
                result = subprocess.run([str(root / 'scripts/package-native.sh'), '--debug', '--output-dir', str(output)],
                                        cwd=root, env=env, capture_output=True, text=True, timeout=90)
                self.assertEqual(result.returncode, 0, result.stderr)
                archive = next(output.glob('*.tar.gz'))
                with tarfile.open(archive, 'r:gz') as tar:
                    executable = next(m for m in tar.getmembers() if m.name.endswith('/agent-relay'))
                    binary = root / ('shared-binary' if shared else 'default-binary')
                    binary.write_bytes(tar.extractfile(executable).read())
                    member = next(m for m in tar.getmembers() if m.name.endswith('/artifactd'))
                    artifactd = root / ('shared-artifactd' if shared else 'default-artifactd')
                    artifactd.write_bytes(tar.extractfile(member).read())
                artifactd.chmod(0o755)
                self.assertEqual(subprocess.check_output([str(artifactd)], text=True).strip(),
                                 'fresh service binary')
                binary.chmod(0o755)
                self.assertEqual(subprocess.check_output([str(binary), '--help'], text=True).strip(),
                                 'fresh host binary')
                self.assertEqual(stale.read_text(), '#!/bin/sh\necho stale\n')

    def test_debug_archive_checksums_and_python_free_smoke(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / 'output'
            proc = subprocess.run([str(BUILDER), '--debug', '--output-dir', str(output)],
                                  cwd=ROOT, text=True, capture_output=True, timeout=300,
                                  preexec_fn=lambda: os.umask(0))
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
                                 {top, *(top + '/' + name for name in ('agent-relay', 'artifactd', 'LICENSE', 'README.txt', 'SHA256SUMS', 'install-native-service.sh'))})
                self.assertTrue(all(m.isdir() or m.isfile() for m in members))
                self.assertEqual(tar.getmember(top).mode & 0o7777, 0o700)
                checksums = tar.extractfile(top + '/SHA256SUMS').read().decode().splitlines()
                self.assertEqual({line.split()[1] for line in checksums}, {'agent-relay', 'artifactd', 'LICENSE', 'README.txt', 'install-native-service.sh'})
                for line in checksums:
                    expected, name = line.split()
                    self.assertEqual(expected, hashlib.sha256(tar.extractfile(top + '/' + name).read()).hexdigest())
                extracted = Path(tmp) / 'extracted'
                extracted.mkdir()
            subprocess.run(['tar', '-xzf', str(archive), '-C', str(extracted)],
                           check=True, preexec_fn=lambda: os.umask(0))
            self.assertEqual(stat.S_IMODE((extracted / top).stat().st_mode), 0o700)
            binary = extracted / top / 'agent-relay'
            empty_path = Path(tmp) / 'empty-path'
            empty_path.mkdir()
            env = dict(os.environ, PATH=str(empty_path))
            result = subprocess.run([str(binary), '--help'], env=env, capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('agent-relay', result.stdout)
            result = subprocess.run([str(extracted / top / 'artifactd'), '--help'],
                                    env=env, capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('serve', result.stdout)
            self.assertNotEqual(subprocess.run([str(BUILDER), '--debug', '--output-dir', str(output)],
                                              cwd=ROOT, capture_output=True, timeout=20).returncode, 0)


if __name__ == '__main__':
    unittest.main()
