"""Real artifactd update through an isolated native service manager."""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest
import urllib.error
import urllib.request

from native_update import (DEFAULT_BINARY, NativeFixture, NativeUpdateRegressions,
                           ROOT, free_port, probe_revision, write_private)


def probe_artifactd_revision(binary):
    port = free_port()
    content_port = free_port((port,))
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        env = {'HOME': str(root), 'PATH': '/usr/bin:/bin',
               'AGENT_ARTIFACTS_HOST': '127.0.0.1',
               'AGENT_ARTIFACTS_PORT': str(port),
               'AGENT_ARTIFACTS_CONTENT_PORT': str(content_port),
               'AGENT_ARTIFACTS_DIR': str(root / 'artifacts')}
        proc = subprocess.Popen([str(binary), 'serve'], env=env,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 10
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            while time.monotonic() < deadline:
                if proc.poll() is not None:
                    raise AssertionError(f'artifactd probe exited with {proc.returncode}')
                try:
                    with opener.open(f'http://127.0.0.1:{port}/healthz', timeout=2) as response:
                        revision = json.load(response)['revision']['commit']
                    if revision:
                        return revision
                except (OSError, urllib.error.URLError, KeyError, TypeError):
                    time.sleep(0.05)
            raise AssertionError('artifactd probe reported no verified revision')
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)


def artifactd_binary(wanted_revision):
    explicit = os.environ.get('RELAY_ARTIFACTD_BINARY')
    target = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'rust/target'))
    built = target / 'debug/artifactd'
    candidates = [Path(explicit)] if explicit else [built, ROOT / 'rust/target/debug/artifactd']
    for path in candidates:
        if not path.exists():
            continue
        try:
            if probe_artifactd_revision(path) == wanted_revision:
                return path
        except AssertionError:
            if explicit:
                raise
    if explicit:
        raise AssertionError('RELAY_ARTIFACTD_BINARY revision does not match the relay candidate')
    subprocess.run(['cargo', 'build', '--locked', '--manifest-path', str(ROOT / 'rust/Cargo.toml')],
                   check=True, timeout=1200)
    if not built.exists():
        raise AssertionError(f'artifactd was not built at {built}')
    revision = probe_artifactd_revision(built)
    if revision != wanted_revision:
        raise AssertionError(
            f'built artifactd revision {revision} does not match relay candidate {wanted_revision}')
    return built


class ArtifactUpdate(unittest.TestCase):
    @contextlib.contextmanager
    def installed(self):
        wanted = probe_revision(Path(os.environ.get('RELAY_NATIVE_BINARY', DEFAULT_BINARY)))
        artifact = artifactd_binary(wanted)
        old_artifact = Path(os.environ.get('RELAY_PREVIOUS_ARTIFACTD_BINARY', artifact)).read_bytes()
        new_artifact = artifact.read_bytes()
        if old_artifact == new_artifact:
            new_artifact += b'\n# artifact update candidate\n'
        relay = Path(os.environ.get('RELAY_PREVIOUS_NATIVE_BINARY', DEFAULT_BINARY)).read_bytes()
        target = Path(os.environ.get('RELAY_NATIVE_BINARY', DEFAULT_BINARY)).read_bytes()
        if relay == target:
            target += b'\n# relay update candidate\n'
        with tempfile.TemporaryDirectory() as tmp:
            fixture = NativeFixture(self, Path(tmp).resolve(), relay, target)
            artifact_process = [None]
            starts = []
            fail_new = [False]
            installed = fixture.old_package / 'artifactd'
            candidate = fixture.candidate_package / 'artifactd'
            for package, data in ((fixture.old_package, old_artifact), (fixture.candidate_package, new_artifact)):
                write_private(package / 'artifactd', data, 0o755)
                with (package / 'SHA256SUMS').open('a') as sums:
                    sums.write(f'{hashlib.sha256(data).hexdigest()}  artifactd\n')

            def stop():
                process, artifact_process[0] = artifact_process[0], None
                if process is not None:
                    process.terminate()
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5)

            def manager(args):
                if 'disable' in args or args[0] == 'bootout':
                    stop()
                elif 'restart' in args or 'enable' in args or args[0] in ('kickstart', 'bootstrap'):
                    stop()
                    starts.append(installed.read_bytes())
                    if not (fail_new[0] and (starts[-1] == new_artifact or fail_new[0] == "all")):
                        env = dict(HOME=str(fixture.home), PATH='/usr/bin:/bin',
                                   AGENT_ARTIFACTS_HOST='127.0.0.1', AGENT_ARTIFACTS_PORT='43126',
                                   AGENT_ARTIFACTS_CONTENT_PORT='43127',
                                   AGENT_ARTIFACTS_DIR=str(fixture.root / 'artifacts'))
                        artifact_process[0] = subprocess.Popen([str(installed), 'serve'], env=env,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                elif 'show' in args:
                    return 0, 'loaded\n' if artifact_process[0] else 'not-found\n'
                elif args[0] == 'print':
                    return (0 if artifact_process[0] else 1), ''
                return 0, ''

            fixture.artifact_manager = manager
            try:
                fixture.install(artifacts=True)
                fixture.wait_ready()
                fixture.write_release()
                NativeUpdateRegressions.approve_candidate(self, fixture, '1.2.3', schema=1)
                yield fixture, installed, old_artifact, new_artifact, starts, fail_new
            finally:
                fixture.cleanup()
                stop()

    def health(self):
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            try:
                with opener.open('http://127.0.0.1:43126/healthz', timeout=1) as response:
                    return json.load(response)
            except (OSError, urllib.error.URLError):
                time.sleep(0.05)
        self.fail('artifact service did not become healthy')

    def test_updates_artifactd_and_checksums_with_healthy_service(self):
        with self.installed() as (fixture, installed, old, new, starts, _):
            transaction = fixture.prepare()
            applied = fixture.cli('release', 'apply-native', '--transaction-id', transaction, '--wait-seconds', '5')
            self.assertEqual(json.loads(applied.stdout)['phase'], 'activated')
            self.assertEqual(installed.read_bytes(), new)
            self.assertEqual(starts[-1], new)
            self.assertTrue(self.health()['revision']['commit'])
            self.assertIn(f'{hashlib.sha256(new).hexdigest()}  artifactd',
                          (fixture.old_package / 'SHA256SUMS').read_text())
            self.assertEqual(fixture.installed.read_bytes(), fixture.candidate_bytes)

    def test_unhealthy_artifactd_restores_old_file_without_rolling_back_relay(self):
        with self.installed() as (fixture, installed, old, new, starts, fail_new):
            fail_new[0] = True
            transaction = fixture.prepare()
            result = fixture.cli('release', 'apply-native', '--transaction-id', transaction,
                                 '--wait-seconds', '5', check=None)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn('artifact', result.stderr.lower())
            self.assertEqual(starts[-2:], [new, old])
            self.assertEqual(installed.read_bytes(), old)
            self.assertTrue(self.health()['revision']['commit'])
            self.assertEqual(fixture.installed.read_bytes(), fixture.candidate_bytes)
            self.assertEqual(fixture.wait_ready(fixture.target_commit), fixture.target_commit)
            self.assertIn(f'{hashlib.sha256(old).hexdigest()}  artifactd',
                          (fixture.old_package / 'SHA256SUMS').read_text())

    def test_recovery_completes_interrupted_artifact_checksum(self):
        with self.installed() as (fixture, installed, old, new, starts, _):
            transaction = fixture.prepare()
            marker = fixture.root / 'artifact-renamed'
            env = dict(fixture.env, AGENT_RELAY_TEST_ARTIFACT_RENAMED=str(marker))
            process = subprocess.Popen([str(fixture.installed), 'release', 'apply-native',
                                        '--transaction-id', transaction, '--wait-seconds', '5'],
                                       env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            try:
                deadline = time.monotonic() + 30
                while not marker.exists() and process.poll() is None and time.monotonic() < deadline:
                    time.sleep(0.05)
                self.assertTrue(marker.exists(), 'updater did not reach the artifact rename boundary')
                self.assertEqual(installed.read_bytes(), new)
                sums = fixture.old_package / 'SHA256SUMS'
                self.assertIn(f'{hashlib.sha256(old).hexdigest()}  artifactd', sums.read_text())
            finally:
                if process.poll() is None:
                    process.kill()
                stdout, stderr = process.communicate(timeout=10)
            self.assertLess(process.returncode, 0, (stdout + stderr).decode(errors='replace'))
            recovered = fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5')
            self.assertEqual(json.loads(recovered.stdout)['phase'], 'activated')
            self.assertEqual(installed.read_bytes(), new)
            self.assertIn(f'{hashlib.sha256(new).hexdigest()}  artifactd', sums.read_text())
            self.assertEqual(starts[-1], new)
            self.assertTrue(self.health()['revision']['commit'])
            self.assertEqual(fixture.installed.read_bytes(), fixture.candidate_bytes)

    def test_failed_rollback_health_keeps_transaction_for_recovery(self):
        with self.installed() as (fixture, installed, old, new, starts, fail_new):
            fail_new[0] = "all"
            transaction = fixture.prepare()
            result = fixture.cli('release', 'apply-native', '--transaction-id', transaction,
                                 '--wait-seconds', '5', check=None, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(installed.read_bytes(), old)
            self.assertTrue((fixture.update_dir / 'transaction.json').exists())
            fail_new[0] = False
            result = fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5',
                                 check=None, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(installed.read_bytes(), old)
            self.assertTrue(self.health()['ok'])
            self.assertFalse((fixture.update_dir / 'transaction.json').exists())
