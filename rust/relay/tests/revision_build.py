"""Build revision provenance uses only a clean, current checkout."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]
SOURCE = ROOT / 'rust/relay/build.rs'


class RevisionBuild(unittest.TestCase):
    def test_clean_dirty_untracked_and_changed_head(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            crate = root / 'rust/relay'
            (crate / 'src').mkdir(parents=True)
            (crate / 'Cargo.toml').write_text('[package]\nname="fixture"\nversion="0.1.0"\n')
            (crate / 'Cargo.lock').write_text('lock\n')
            (crate / 'build.rs').write_bytes(SOURCE.read_bytes())
            source = crate / 'src/main.rs'
            source.write_text('fn main() {}\n')

            def git(*args):
                return subprocess.check_output(['/usr/bin/git', *args], cwd=root,
                                               stderr=subprocess.DEVNULL).decode().strip()

            git('init', '-q')
            git('config', 'user.name', 'Synthetic')
            git('config', 'user.email', 'synthetic@example.invalid')
            git('add', '.')
            git('commit', '-qm', 'initial')
            exe = root / '.git/probe'
            subprocess.run(['rustc', str(SOURCE), '-o', str(exe)], check=True)

            def probe(manifest=crate):
                env = dict(os.environ, CARGO_MANIFEST_DIR=str(manifest),
                           AGENT_RELAY_BUILD_COMMIT='f' * 40)
                output = subprocess.check_output([str(exe)], env=env, text=True)
                prefix = 'cargo:rustc-env=AGENT_RELAY_BUILD_COMMIT='
                values = [line[len(prefix):] for line in output.splitlines()
                          if line.startswith(prefix)]
                self.assertTrue(values)
                for line in output.splitlines():
                    if line.startswith('cargo:rerun-if-changed='):
                        self.assertTrue(Path(line.split('=', 1)[1]).exists(), line)
                return values[-1]

            first = git('rev-parse', 'HEAD')
            self.assertEqual(probe(), first)
            source.write_text('dirty\n')
            self.assertEqual(probe(), '')
            git('checkout', '--', 'rust/relay/src/main.rs')
            (crate / 'Cargo.lock').write_text('dirty\n')
            self.assertEqual(probe(), '')
            git('checkout', '--', 'rust/relay/Cargo.lock')
            untracked = crate / 'src/untracked.rs'
            untracked.write_text('dirty\n')
            self.assertEqual(probe(), '')
            untracked.unlink()
            source.write_text('new commit\n')
            git('add', '.')
            git('commit', '-qm', 'next')
            second = git('rev-parse', 'HEAD')
            self.assertNotEqual(first, second)
            self.assertEqual(probe(), second)
            git('checkout', '-q', first)
            self.assertEqual(probe(), first)
            self.assertEqual(probe(root / 'missing'), '')


if __name__ == '__main__':
    unittest.main()
