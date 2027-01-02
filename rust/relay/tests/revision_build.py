"""Build revision provenance uses only a clean, current checkout."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from helper import ROOT

SOURCE = ROOT / 'rust/relay/build.rs'
SHARED = ROOT / 'rust/build_revision.rs'
ARTIFACT = ROOT / 'rust/build.rs'


class RevisionBuild(unittest.TestCase):
    def test_clean_dirty_untracked_and_changed_head(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            crate = root / 'rust/relay'
            (crate / 'src').mkdir(parents=True)
            (crate / 'Cargo.toml').write_text('[package]\nname="fixture"\nversion="0.1.0"\n')
            (crate / 'Cargo.lock').write_text('lock\n')
            (crate / 'build.rs').write_bytes(SOURCE.read_bytes())
            (root / 'rust/build_revision.rs').write_bytes(SHARED.read_bytes())
            skill = root / 'skills/agent-relay/SKILL.md'
            console = crate / 'src/web/console/console.js'
            example = root / 'config/agents.example.json'
            for embedded in (skill, console, example):
                embedded.parent.mkdir(parents=True, exist_ok=True)
                embedded.write_text('original\n')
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

            def probe(manifest=crate, profile='release'):
                env = dict(os.environ, CARGO_MANIFEST_DIR=str(manifest), PROFILE=profile,
                           AGENT_RELAY_BUILD_COMMIT='f' * 40)
                output = subprocess.check_output([str(exe)], env=env, text=True)
                prefix = 'cargo:rustc-env=AGENT_RELAY_BUILD_COMMIT='
                values = [line[len(prefix):] for line in output.splitlines()
                          if line.startswith(prefix)]
                self.assertTrue(values)
                for line in output.splitlines():
                    if line.startswith('cargo:rerun-if-changed='):
                        self.assertTrue(Path(line.split('=', 1)[1]).exists(), line)
                watched = {line.split('=', 1)[1] for line in output.splitlines()
                           if line.startswith('cargo:rerun-if-changed=')}
                if manifest == crate:
                    self.assertIn(str(skill.parent), watched)
                    self.assertIn(str(crate / 'src'), watched)
                    self.assertIn(str(example if example.exists() else root), watched)
                return values[-1]

            first = git('rev-parse', 'HEAD')
            self.assertEqual((probe(), probe(profile='debug')), (first, first))
            example.unlink()
            example.parent.rmdir()
            self.assertEqual(probe(), '')
            example.parent.mkdir()
            git('checkout', '--', str(example.relative_to(root)))
            for embedded in (skill, console, example):
                embedded.write_text('dirty\n')
                self.assertEqual((probe(), probe(profile='debug')), ('', 'd' * 40))
                git('checkout', '--', str(embedded.relative_to(root)))
            for folder in (skill.parent, console.parent):
                untracked_input = folder / 'added.txt'
                untracked_input.write_text('new\n')
                self.assertEqual((probe(), probe(profile='debug')), ('', 'd' * 40))
                untracked_input.unlink()
            source.write_text('dirty\n')
            self.assertEqual(probe(), '')
            git('checkout', '--', 'rust/relay/src/main.rs')
            (root / 'rust/build_revision.rs').write_text('dirty\n')
            self.assertEqual(probe(), '')
            git('checkout', '--', 'rust/build_revision.rs')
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


    def test_artifact_revision_uses_its_own_inputs_and_shared_logic(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            crate = root / 'rust'
            (crate / 'src').mkdir(parents=True)
            (crate / 'build.rs').write_bytes(ARTIFACT.read_bytes())
            (crate / 'build_revision.rs').write_bytes(SHARED.read_bytes())
            for name in ('Cargo.toml', 'Cargo.lock', 'src/main.rs'):
                (crate / name).write_text('fixture\n')
            def git(*args):
                return subprocess.check_output(['/usr/bin/git', *args], cwd=root,
                                               stderr=subprocess.DEVNULL).decode().strip()
            git('init', '-q')
            git('config', 'user.name', 'Synthetic')
            git('config', 'user.email', 'synthetic@example.invalid')
            git('add', '.')
            git('commit', '-qm', 'initial')
            exe = root / '.git/probe'
            subprocess.run(['rustc', str(ARTIFACT), '-o', str(exe)], check=True)
            def probe():
                output = subprocess.check_output([str(exe)], env=dict(os.environ, CARGO_MANIFEST_DIR=str(crate)), text=True)
                return [line.split('=', 1)[1] for line in output.splitlines()
                        if line.startswith('cargo:rustc-env=AGENT_RELAY_BUILD_COMMIT=')][-1].split('=', 1)[1]
            self.assertEqual(probe(), git('rev-parse', 'HEAD'))
            for name in ('src/main.rs', 'build_revision.rs'):
                (crate / name).write_text('dirty\n')
                self.assertEqual(probe(), '')
                git('checkout', '--', str((crate / name).relative_to(root)))
            (crate / 'src/added.rs').write_text('untracked\n')
            self.assertEqual(probe(), '')

    def test_cargo_rebuilds_when_embedded_inputs_change(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            crate = root / 'rust/relay'
            (crate / 'src').mkdir(parents=True)
            (crate / 'Cargo.toml').write_text('[package]\nname="fixture"\nversion="0.1.0"\nedition="2021"\n')
            (crate / 'Cargo.lock').write_text('version = 4\n\n[[package]]\nname = "fixture"\nversion = "0.1.0"\n')
            (crate / 'build.rs').write_bytes(SOURCE.read_bytes())
            (root / 'rust/build_revision.rs').write_bytes(SHARED.read_bytes())
            (crate / 'src/main.rs').write_text(
                'const SKILL: &str = include_str!("../../../skills/agent-relay/SKILL.md");\n'
                'const UI: &str = include_str!("web/console/console.js");\n'
                'fn main() { println!("{}:{}:{}", env!("AGENT_RELAY_BUILD_COMMIT"), SKILL.trim(), UI.trim()); }\n')
            skill = root / 'skills/agent-relay/SKILL.md'
            console = crate / 'src/web/console/console.js'
            for path in (skill, console):
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text('original\n')
            def git(*args):
                return subprocess.check_output(['/usr/bin/git', *args], cwd=root,
                                               stderr=subprocess.DEVNULL).decode().strip()
            git('init', '-q')
            git('config', 'user.name', 'Synthetic')
            git('config', 'user.email', 'synthetic@example.invalid')
            git('add', '.')
            git('commit', '-qm', 'initial')
            env = dict(os.environ, CARGO_TARGET_DIR=str(root / '.git/target'), CARGO_INCREMENTAL='0')
            def build():
                subprocess.run(['cargo', 'build', '--locked', '--offline', '--manifest-path', str(crate / 'Cargo.toml')],
                               env=env, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                return subprocess.check_output([str(root / '.git/target/debug/fixture')], text=True).strip()
            commit = git('rev-parse', 'HEAD')
            self.assertEqual(build(), commit + ':original:original')
            for path in (skill, console):
                path.write_text('changed\n')
                self.assertEqual(build().split(':')[0], 'd' * 40, path)
                git('checkout', '--', str(path.relative_to(root)))
                self.assertEqual(build(), commit + ':original:original')


if __name__ == '__main__':
    unittest.main()
