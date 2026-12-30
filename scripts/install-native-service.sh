#!/usr/bin/env bash
# Opt-in per-user native service. Does not modify Python services or state.
set -euo pipefail
usage() { printf 'Usage: %s install --token-file PATH --agents-file PATH [--port PORT] [--artifacts] | uninstall | switch | switch-back\nExit 3: installed, but a service does not answer /healthz.\n' "${0##*/}"; }
for key in AGENT_RELAY_WORKER_TOKEN AGENT_RELAY_TEAM_TOKEN AGENT_RELAY_PARENT_TASK_ID; do
  if [ "${!key+x}" ]; then printf 'Owner context required\n' >&2; exit 1; fi
done
[ "$(id -u)" -ne 0 ] || { printf 'A non-root user is required\n' >&2; exit 1; }
[ "${HOME:-}" ] && [[ "$HOME" = /* ]] || { printf 'HOME must be an absolute path\n' >&2; exit 1; }
case "$(uname -s)" in
  Linux)
    platform=linux
    unit="$HOME/.config/systemd/user/agent-relay-native.service"
    artifacts_unit="$HOME/.config/systemd/user/agent-relay-native-artifacts.service" ;;
  Darwin)
    platform=macos
    unit="$HOME/Library/LaunchAgents/com.agent-relay.native.plist"
    artifacts_unit="$HOME/Library/LaunchAgents/com.agent-relay.native.artifacts.plist" ;;
  *) printf 'Unsupported operating system\n' >&2; exit 1 ;;
esac
marker='installed by agent-relay native service installer v1'
uid=$(id -u)
operation=${1:-}; [ "$#" -gt 0 ] && shift || true
if [ "$operation" = --help ] || [ "$operation" = -h ]; then usage; exit 0; fi
case "$operation" in install|uninstall|switch|switch-back) ;; *) usage >&2; exit 2 ;; esac
if [ "$operation" = switch ] || [ "$operation" = switch-back ]; then
  [ "$#" -eq 0 ] || { usage >&2; exit 2; }
  # The Python service is being replaced, so python3 is already on this machine.
  command -v python3 >/dev/null 2>&1 || { printf 'python3 is required to switch services\n' >&2; exit 1; }
  package=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
  exec python3 -I - "$operation" "$platform" "$package/agent-relay" <<'PY'
import base64, contextlib, datetime, fcntl, hashlib, json, os, plistlib, re, shlex, shutil, signal, socket, sqlite3, stat, subprocess, sys, tempfile, time, urllib.request
from pathlib import Path

operation, platform, binary = sys.argv[1:]
mac = platform == 'macos'
home, uid = Path(os.environ['HOME']), os.getuid()
state = home / '.local/state/agent-relay'
token_file = home / '.config/agent-relay/token'
work = home / '.local/state/agent-relay-switch'
record_file = work / 'record.json'
cli = home / '.local/bin/agent-relay'
units = home / ('Library/LaunchAgents' if mac else '.config/systemd/user')
PYTHON_ID, TIMER_ID, NATIVE_ID = (('com.agent-relay', 'com.agent-relay.update', 'com.agent-relay.native.switched') if mac else
    ('agent-relay.service', 'agent-relay-update.timer', 'agent-relay-native-switched.service'))
suffix = '.plist' if mac else ''
python_unit, timer_unit, native_unit = (units / (name + suffix) for name in (PYTHON_ID, TIMER_ID, NATIVE_ID))
MARKER = 'switched from the Python service by the agent-relay native installer v1'
BACK = 'Run "install-native-service.sh switch-back" to restore the Python service.'

class Refused(Exception):
    pass

def manager(*args, check=True):
    command = ['launchctl', *args] if mac else ['systemctl', '--user', *args]
    done = subprocess.run(command, capture_output=True, text=True, timeout=60)
    if check and done.returncode:
        raise Refused(f'"{" ".join(command)}" failed: {done.stderr.strip()}')
    return done.returncode == 0

def loaded(name):
    return manager(*(['print', f'gui/{uid}/{name}'] if mac else ['is-active', '--quiet', name]), check=False)

def start(name, unit):
    if mac:
        manager('enable', f'gui/{uid}/{name}')
        if not loaded(name):
            manager('bootstrap', f'gui/{uid}', str(unit))
    else:
        manager('daemon-reload')
        manager('enable', '--now', name)

def turned_off(name):
    """Whether launchd already keeps a job from loading, which only its owner can have asked for."""
    listed = subprocess.run(['launchctl', 'print-disabled', f'gui/{uid}'], capture_output=True, text=True, timeout=60)
    return re.search(rf'"{re.escape(name)}" => (disabled|true)', listed.stdout) is not None

def stop(name):
    """Stops a service and keeps it from returning at the next login."""
    if mac:
        manager('disable', f'gui/{uid}/{name}')
        if loaded(name):
            manager('bootout', f'gui/{uid}/{name}')
    else:
        manager('disable', '--now', name)

def python_definition():
    """The values in the definition scripts/install-service.sh writes, and nothing else."""
    changed = Refused(f'{python_unit} is not what scripts/install-service.sh writes; nothing was changed. '
                      'Run that installer again, or switch by hand.')
    if python_unit.is_symlink() or not python_unit.is_file():
        raise Refused(f'No Python service definition at {python_unit}; install it with scripts/install-service.sh first.')
    try:
        if mac:
            data = plistlib.loads(python_unit.read_bytes())
            env, checkout = data['EnvironmentVariables'], data['WorkingDirectory']
            port, search = env['A2A_RELAY_PORT'], env['PATH']
            log = str(state / 'relay.log')
            expected = {'Label': PYTHON_ID, 'ProgramArguments': [data['ProgramArguments'][0], checkout + '/src/server.py'],
                        'WorkingDirectory': checkout, 'EnvironmentVariables': {'PATH': search, 'A2A_RELAY_PORT': port},
                        'RunAtLoad': True, 'KeepAlive': True, 'StandardOutPath': log, 'StandardErrorPath': log}
            if data != expected:
                raise changed
        else:
            if Path(str(python_unit) + '.d').exists():
                raise changed
            match = re.fullmatch(
                r'\[Unit\]\nDescription=agent-relay local task service\nAfter=network.target\n\n\[Service\]\n'
                r'Type=simple\nWorkingDirectory=(?P<checkout>.+)\nEnvironment=PATH=(?P<search>\S+)\n'
                r'Environment=A2A_RELAY_PORT=(?P<port>\d+)\nExecStart=\S+ (?P=checkout)/src/server.py\n'
                r'Restart=on-failure\nRestartSec=2\n\n\[Install\]\nWantedBy=default.target\n', python_unit.read_text())
            if not match:
                raise changed
            checkout, search, port = match.group('checkout', 'search', 'port')
        return {'checkout': checkout, 'search': search, 'port': int(port)}
    except (ValueError, KeyError, IndexError, TypeError, plistlib.InvalidFileException):
        raise changed from None

def get(port, path, token=None):
    headers = {'Authorization': 'Bearer ' + token} if token else {}
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(urllib.request.Request(f'http://127.0.0.1:{port}{path}', headers=headers), timeout=2) as response:
        return json.load(response)

def healthy(port, native):
    """Waits for an authenticated answer from the wanted runtime; only the native one reports a schema."""
    for _ in range(40):
        try:
            if ('schema' in get(port, '/healthz')) == native:
                get(port, '/v1/status', token_file.read_text().strip())
                return True
        except (OSError, ValueError):
            pass
        time.sleep(.25)
    return False

def refuse_work(port):
    """Refuses while the relay runs or holds back work, which stopping it would cut off."""
    token = token_file.read_text().strip()
    status = get(port, '/v1/status', token)
    flows = get(port, '/v1/workflows', token)['workflows']
    running = sum(flow.get('status') == 'running' for flow in flows)
    if status.get('active') != 0 or status.get('queued') != 0 or running:
        raise Refused(f'The relay has {status.get("active")} running and {status.get("queued")} queued tasks and '
                      f'{running} running workflows. See them with "agent-relay status" and "agent-relay history", '
                      'and switch when they are done or cancelled.')

def idle(port):
    """Refuses unless the Python relay answers and is idle; returns its registry path."""
    try:
        health = get(port, '/healthz')
        if 'schema' in health:
            raise Refused(f'Port {port} is answered by a native relay, not the Python service.')
        refuse_work(port)
        return health['registry']
    except (OSError, ValueError, KeyError) as exc:
        raise Refused(f'The Python relay on port {port} did not answer with its token ({exc}). Start it first.') from None

def _git(path, *args):
    git = shutil.which('git')
    if not git:
        return None
    try:
        result = subprocess.run([git, '-C', str(path), *args], capture_output=True,
                                text=True, timeout=5, env={'PATH': os.environ.get('PATH', '/usr/bin:/bin'),
                                                            'HOME': str(home), 'GIT_CONFIG_NOSYSTEM': '1',
                                                            'GIT_CONFIG_GLOBAL': os.devnull,
                                                            'GIT_TERMINAL_PROMPT': '0'})
    except (OSError, subprocess.SubprocessError):
        return None
    return result.stdout.strip() if result.returncode == 0 else None

def _managed_worktrees(path):
    if path.is_symlink() or not path.is_dir():
        return False
    try:
        children = list(path.iterdir())
    except OSError:
        return False
    if not children:
        return True
    db_path = state / 'teams.sqlite3'
    if db_path.is_symlink() or not db_path.is_file():
        return False
    try:
        uri = 'file:' + str(db_path.resolve()) + '?mode=ro'
        with sqlite3.connect(uri, uri=True, timeout=2) as db:
            rows = db.execute('SELECT p.run_id, a.participant_id, p.assignment_revision, '
                              'p.source_repo, p.base_commit, p.branch, p.worktree '
                              'FROM dispatch_provenance p JOIN assignments a '
                              'ON a.run_id=p.run_id AND a.id=p.assignment_id').fetchall()
    except (OSError, sqlite3.Error, ValueError):
        return False
    expected = {}
    for run_id, participant, revision, source_value, base, branch, worktree in rows:
        if worktree is None and branch is None:
            continue
        if (not isinstance(run_id, str) or not isinstance(participant, str)
                or not isinstance(revision, int) or revision < 1
                or not isinstance(source_value, str) or not Path(source_value).is_absolute()
                or not isinstance(base, str) or len(base) not in (40, 64)
                or not re.fullmatch(r'[0-9a-fA-F]+', base)
                or not isinstance(branch, str) or not isinstance(worktree, str)):
            return False
        run_key = hashlib.sha256(run_id.encode()).hexdigest()[:20]
        participant_key = hashlib.sha256(participant.encode()).hexdigest()[:20]
        suffix = '' if revision == 1 else f'-r{revision}'
        target = path / run_key / (participant_key + suffix)
        if Path(worktree) != target or target.is_symlink() or not target.is_dir():
            return False
        expected[str(target)] = (source_value, base, branch)
    actual = set()
    for run_dir in children:
        if run_dir.is_symlink() or not run_dir.is_dir() or not re.fullmatch(r'[0-9a-f]{20}', run_dir.name):
            return False
        try:
            leaves = list(run_dir.iterdir())
        except OSError:
            return False
        for target in leaves:
            if target.is_symlink() or not target.is_dir() or not re.fullmatch(r'[0-9a-f]{20}(?:-r(?:[2-9]|[1-9][0-9]+))?', target.name):
                return False
            key = str(target)
            record = expected.get(key)
            if record is None:
                return False
            source_value, base, branch = record
            if (target / '.git').is_symlink() or not (target / '.git').is_file():
                return False
            top = _git(target, 'rev-parse', '--show-toplevel')
            common = _git(target, 'rev-parse', '--git-common-dir')
            current_branch = _git(target, 'symbolic-ref', '--quiet', '--short', 'HEAD')
            source = Path(source_value)
            source_top = _git(source, 'rev-parse', '--show-toplevel')
            source_common = _git(source, 'rev-parse', '--git-common-dir')
            try:
                canonical_target = target.resolve(strict=True)
                canonical_source = source.resolve(strict=True)
                common_path = Path(common) if common and Path(common).is_absolute() else target / (common or '')
                source_common_path = Path(source_common) if source_common and Path(source_common).is_absolute() else source / (source_common or '')
                canonical_common = common_path.resolve(strict=True)
                canonical_source_common = source_common_path.resolve(strict=True)
            except (OSError, TypeError, ValueError):
                return False
            if (top is None or Path(top).resolve() != canonical_target or source_top is None
                    or Path(source_top).resolve() != canonical_source or current_branch != branch
                    or canonical_common != canonical_source_common):
                return False
            resolved_base = _git(target, 'rev-parse', '--verify', base + '^{commit}')
            head = _git(target, 'rev-parse', '--verify', 'HEAD^{commit}')
            ancestor = _git(target, 'merge-base', '--is-ancestor', base, 'HEAD')
            status = _git(target, 'status', '--porcelain', '--untracked-files=all')
            if (not resolved_base or resolved_base.lower() != base.lower() or not head
                    or ancestor is None or status is None or status):
                return False
            actual.add(key)
    return actual == set(expected)

def _dedicated_history(path):
    if path.is_symlink() or not path.is_dir():
        return False
    if not any(path.iterdir()):
        return True
    git_dir = path / '.git'
    if git_dir.is_symlink() or not git_dir.is_dir():
        return False
    top = _git(path, 'rev-parse', '--show-toplevel')
    remotes = _git(path, 'remote')
    status = _git(path, 'status', '--porcelain', '--untracked-files=all')
    tracked = _git(path, 'ls-tree', '-r', '-z', 'HEAD')
    try:
        canonical = path.resolve(strict=True)
    except OSError:
        return False
    if top is None or Path(top).resolve() != canonical or remotes is None or remotes or status is None or status:
        return False
    if tracked is None:
        return False
    for entry in tracked.split('\0'):
        if not entry:
            continue
        metadata, separator, name = entry.partition('\t')
        fields = metadata.split()
        parts = name.split('/')
        if (not separator or len(fields) != 3 or fields[0] == '120000'
                or len(parts) != 3 or parts[0] != 'runs'
                or not re.fullmatch(r'[A-Za-z0-9_-]{1,128}', parts[1])
                or parts[2] not in ('run.json', 'specification.md', 'decisions.json',
                                    'milestones.json', 'artifacts.json')):
            return False
    for root, dirs, files in os.walk(path, followlinks=False):
        if Path(root) == path:
            dirs.remove('.git')
        if any((Path(root) / name).is_symlink() for name in dirs + files):
            return False
    return True

def check_state():
    worktrees = state / 'worktrees'
    if worktrees.is_symlink() or (worktrees.exists() and not _managed_worktrees(worktrees)):
        raise Refused(f'{worktrees} exists: it is not proven to be a clean managed worktree layout, so nothing was changed.')
    history = state / 'team-history'
    if history.is_symlink() or (history.exists() and not _dedicated_history(history)):
        raise Refused(f'{history} exists: it is not a clean dedicated history repository, so nothing was changed.')
    barrier = state / 'update/admission-barrier.json'
    if barrier.is_file() or (barrier.is_dir() and any(barrier.iterdir())):
        raise Refused(f'{barrier} exists: it is not proven that both relays can use it, so nothing was changed.')

def state_lock():
    """The lock a running relay of either kind holds on its state folder."""
    handle = open(state / 'executions.lock', 'a+b')
    try:
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return handle
    except OSError:
        handle.close()

def environment(port, registry, search, folder, xdg):
    return {'AGENT_RELAY_HOST': '127.0.0.1', 'AGENT_RELAY_PORT': str(port), 'AGENT_RELAY_STATE_DIR': str(folder),
            'XDG_STATE_HOME': str(xdg), 'AGENT_RELAY_AGENTS_FILE': registry,
            'AGENT_RELAY_TOKEN_FILE': str(token_file), 'PATH': search}

def probe(definition, registry):
    """Starts the native binary on a free port and an empty state folder with the real registry and token."""
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    with tempfile.TemporaryDirectory() as tmp, tempfile.TemporaryFile() as errors:
        root = Path(tmp).resolve()  # the relay opens no database through a symlink, such as macOS /var
        env = dict(environment(port, registry, definition['search'], root / 'state', root / 'xdg'), HOME=str(home))
        child = subprocess.Popen([binary, 'serve'], env=env, cwd=definition['checkout'],
                                 stdout=subprocess.DEVNULL, stderr=errors)
        try:
            if not healthy(port, native=True) or child.poll() is not None:
                errors.seek(0)
                reason = errors.read(4000).decode(errors='replace').strip() or 'no healthy answer'
                raise Refused(f'The native relay does not accept this setup, so nothing was changed: {reason}')
        finally:
            child.kill()
            child.wait()

def native_definition(definition, registry):
    env = environment(definition['port'], registry, definition['search'], state, home / '.local/state')
    if mac:
        data = plistlib.dumps({'Label': NATIVE_ID, 'ProgramArguments': [binary, 'serve'],
                               'WorkingDirectory': definition['checkout'], 'EnvironmentVariables': env,
                               'RunAtLoad': True, 'KeepAlive': {'SuccessfulExit': False}})
        return data.replace(b'?>\n', f'?>\n<!-- {MARKER} -->\n'.encode(), 1)

    def quote(value):
        return value.replace('\\', '\\\\').replace('"', '\\"').replace('%', '%%')
    lines = ''.join(f'Environment="{key}={quote(value)}"\n' for key, value in env.items())
    checkout = definition['checkout'].replace('%', '%%')
    return (f'# {MARKER}\n[Unit]\nDescription=Agent Relay native service (switched)\n[Service]\n'
            f'WorkingDirectory={checkout}\nExecStart="{quote(binary)}" serve\n{lines}'
            'UnsetEnvironment=AGENT_RELAY_TOKEN A2A_RELAY_TOKEN A2A_RELAY_TOKEN_FILE AGENT_RELAY_WORKER_TOKEN '
            'AGENT_RELAY_TEAM_TOKEN AGENT_RELAY_PARENT_TASK_ID\nRestart=on-failure\n[Install]\n'
            'WantedBy=default.target\n').encode()

def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    partial = path.with_name('.' + path.name + '.tmp')
    partial.unlink(missing_ok=True)
    with open(os.open(partial, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), 'wb') as handle:
        handle.write(data)
        handle.flush(), os.fsync(handle.fileno())
    os.replace(partial, path)

def backup():
    """Copies the SQLite files once the stopped Python service has let go of them."""
    for _ in range(40):
        lock = state_lock()
        if lock:
            break
        time.sleep(.25)
    else:
        raise Refused('Something still holds the state folder after the Python service stopped.')
    with lock:
        target = work / ('backup-' + datetime.datetime.now().strftime('%Y%m%d-%H%M%S-%f'))
        target.mkdir(mode=0o700)
        for source in state.glob('*.sqlite3*'):
            shutil.copyfile(source, target / source.name)
            os.chmod(target / source.name, 0o600)
    return target

def cli_plan(definition, registry):
    """Replace only the compatibility installer's wrapper, or an absent command."""
    if cli.is_symlink() or (cli.exists() and not cli.is_file()):
        return None
    original = cli.read_bytes() if cli.exists() else None
    if original is not None:
        lines = original.splitlines()
        try:
            args = shlex.split(lines[2].decode())
        except (IndexError, UnicodeError, ValueError):
            return None
        if (len(lines) != 3 or lines[:2] != [b'#!/bin/sh', b'# installed by agent-relay scripts/install-service.sh']
                or len(args) != 6 or args[:2] != ['exec', 'env']
                or args[2] != f"AGENT_RELAY_PORT={definition['port']}"
                or args[4] != definition['checkout'] + '/src/cli.py' or args[5] != '$@'):
            return None
    env = environment(definition['port'], registry, definition['search'], state, home / '.local/state')
    assignments = ' '.join(f'{key}={shlex.quote(value)}' for key, value in env.items())
    native = (f'#!/bin/sh\n# switched by agent-relay native installer\n'
              f'exec env {assignments} {shlex.quote(binary)} "$@"\n').encode()
    return {'original': base64.b64encode(original).decode() if original is not None else None,
            'mode': stat.S_IMODE(cli.stat().st_mode) if original is not None else None,
            'native': base64.b64encode(native).decode()}

def set_cli(plan, forward):
    if plan is None:
        return
    original = base64.b64decode(plan['original']) if plan['original'] is not None else None
    native = base64.b64decode(plan['native'])
    expected, target = (original, native) if forward else (native, original)
    if cli.is_symlink() or (cli.exists() and not cli.is_file()):
        raise Refused(f'{cli} changed during the switch; leave it alone and restore it yourself.')
    current = cli.read_bytes() if cli.exists() else None
    if current == target:
        return
    if current != expected:
        raise Refused(f'{cli} changed during the switch; leave it alone and restore it yourself.')
    if target is None:
        cli.unlink(missing_ok=True)
    else:
        write(cli, target)
        cli.chmod(0o755 if forward else plan['mode'])

@contextlib.contextmanager
def update_exclusion():
    """Keep native release transactions out until Python is running again."""
    update = state / 'update'
    if update.is_symlink():
        raise Refused(f'{update} is a symlink; inspect update state before switching back.')
    update.mkdir(mode=0o700, exist_ok=True)
    meta = update.stat()
    if not stat.S_ISDIR(meta.st_mode) or meta.st_uid != uid or meta.st_mode & 0o077:
        raise Refused(f'{update} is not a private owner directory; inspect update state before switching back.')
    fd = os.open(update / 'transaction.lock', os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
    with os.fdopen(fd, 'a+b') as lock:
        meta = os.fstat(lock.fileno())
        if not stat.S_ISREG(meta.st_mode) or meta.st_uid != uid or meta.st_mode & 0o077:
            raise Refused('Unsafe native update lock; inspect update state before switching back.')
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            raise Refused('A native update is active; finish it before switching back.') from None
        for name in ('transaction.json', 'acquisition-intent.json', 'admission-barrier.json'):
            path = update / name
            if path.exists() or path.is_symlink():
                raise Refused(f'{path} exists; finish or recover the native update before switching back.')
        yield

def restore(record):
    """Puts the Python service and its timer back. Safe to repeat from any point."""
    if python_unit.is_symlink() or not python_unit.is_file():
        raise Refused(f'The Python service definition {python_unit} is missing; restore it with scripts/install-service.sh.')
    port = record.get('port') or python_definition()['port']
    if native_unit.exists() and MARKER not in native_unit.read_text():
        raise Refused(f'{native_unit} is not ours; remove it yourself.')
    set_cli(record.get('cli'), False)
    if native_unit.exists():
        stop(NATIVE_ID)
        native_unit.unlink()
        mac or manager('daemon-reload')
    start(PYTHON_ID, python_unit)
    if record.get('timer_disabled'):
        if mac:
            manager('enable', f'gui/{uid}/{TIMER_ID}')
        if record.get('timer_was_on'):
            start(TIMER_ID, timer_unit)
    if not healthy(port, native=False):
        raise Refused('The Python service was started but does not answer. Check its log, then run switch-back again.')
    record_file.unlink(missing_ok=True)

def switch():
    if record_file.exists():
        record = json.loads(record_file.read_text())
        if record.get('done') and native_unit.exists():
            print('Already switched to the native service. ' + BACK)
            return
        raise Refused('An earlier switch or switch-back was interrupted. ' + BACK)
    if (units / ('com.agent-relay.native.plist' if mac else 'agent-relay-native.service')).exists() or native_unit.exists():
        raise Refused('A native service is already installed; run "install-native-service.sh uninstall" first.')
    if not (os.path.isfile(binary) and os.access(binary, os.X_OK)):
        raise Refused('Package binary unavailable')
    definition = python_definition()
    port = definition['port']
    registry = idle(port)
    lock = state_lock()
    if lock is not None:
        lock.close()
        raise Refused(f'The Python relay does not hold {state}: it uses another state folder. Nothing was changed.')
    check_state()
    probe(definition, registry)
    idle(port)
    timer_on = timer_unit.exists() and (loaded(TIMER_ID) or (not mac and manager('is-enabled', '--quiet', TIMER_ID, check=False)))
    native_bytes = native_definition(definition, registry)
    record = {'port': port, 'timer_was_on': timer_on,
              'timer_disabled': timer_unit.exists() and not (mac and turned_off(TIMER_ID)),
              'cli': cli_plan(definition, registry),
              'native': {'binary': binary, 'checkout': definition['checkout'], 'search': definition['search'],
                         'registry': registry, 'sha256': hashlib.sha256(native_bytes).hexdigest()}}
    work.mkdir(mode=0o700, parents=True, exist_ok=True)
    write(record_file, json.dumps(record).encode())

    def interrupted(number, _):
        raise Refused(f'Stopped by signal {number}.')
    signal.signal(signal.SIGHUP, interrupted)
    signal.signal(signal.SIGTERM, interrupted)
    try:
        if timer_unit.exists():
            stop(TIMER_ID)
        stop(PYTHON_ID)
        copied = backup()
        # The native relay refuses all work unless its state folder is private.
        state.chmod(0o700)
        write(native_unit, native_bytes)
        start(NATIVE_ID, native_unit)
        if not healthy(port, native=True):
            raise Refused('The native relay did not give a healthy, authenticated answer.')
        set_cli(record['cli'], True)
        write(record_file, json.dumps(dict(record, done=True)).encode())
    except BaseException as failure:
        # Report last: after a closed terminal, printing fails too.
        for number in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
            signal.signal(number, signal.SIG_IGN)
        failed = f'Switch failed: {failure or type(failure).__name__}\n'
        try:
            with update_exclusion():
                restore(record)
        except BaseException as again:
            raise Refused(f'{failed}Restoring also failed: {again} Neither service is confirmed running. ' + BACK) from None
        raise Refused(failed + 'The Python service is running again; the native service was removed.') from None
    print(f'The native relay now serves port {port}; the Python service and its timer are off.')
    if record['cli'] is None:
        print(f'Left {cli} unchanged because it is not the compatibility installer wrapper.')
    print(f'SQLite files were copied to {copied}. {BACK}')
    print('Use agent-relay release for native updates. Switch back before using the Python installer.')

try:
    if operation == 'switch':
        switch()
    elif record_file.exists() or native_unit.exists():
        record = json.loads(record_file.read_text()) if record_file.exists() else {}
        port = record.get('port') or python_definition()['port']
        # A native relay that does not answer has no work to lose, and has to be replaced.
        with contextlib.suppress(OSError, ValueError, KeyError):
            if 'schema' in get(port, '/healthz'):
                try:
                    refuse_work(port)
                except Refused as busy:
                    raise Refused(f'{busy} To go back without them, stop {NATIVE_ID} first.') from None
        with update_exclusion():
            restore(record)
        print('The Python service is running again. The backup was not restored; current state is kept.')
    else:
        print('Not switched; nothing to do.')
except (Refused, OSError, ValueError, subprocess.SubprocessError) as error:
    print(error, file=sys.stderr)
    sys.exit(1)
PY
fi
# While switched, even halfway, only switch-back may change the services.
for switched in "$HOME/.local/state/agent-relay-switch/record.json" "$HOME/.config/systemd/user/agent-relay-native-switched.service" "$HOME/Library/LaunchAgents/com.agent-relay.native.switched.plist"; do
  [ ! -e "$switched" ] || { printf 'This relay was switched from Python; run "%s switch-back" first.\n' "${0##*/}" >&2; exit 1; }
done
# The manager's name for a definition: its file name, without .plist for launchd.
service_id() { local name=${1##*/}; printf '%s' "${name%.plist}"; }
check_owned() {
  [ ! -L "$1" ] || { printf 'Refusing symlink service definition\n' >&2; exit 1; }
  [ ! -e "$1" ] || { [ -f "$1" ] && grep -Fqx "# $marker" "$1"; } || { printf 'Refusing unrelated service definition\n' >&2; exit 1; }
}
# Each step returns by itself: a caller that tests the result turns off "set -e".
remove_service() {
  local id
  id=$(service_id "$1")
  if [ "$platform" = linux ]; then
    systemctl --user disable --now "$id" || return 1
    rm -- "$1" || return 1
    systemctl --user daemon-reload
  else
    launchctl print "gui/$uid" >/dev/null || return 1
    if launchctl print "gui/$uid/$id" >/dev/null 2>&1; then
      launchctl bootout "gui/$uid/$id" || return 1
    fi
    rm -- "$1"
  fi
}
if [ "$operation" = uninstall ]; then
  [ "$#" -eq 0 ] || { usage >&2; exit 2; }
  check_owned "$unit"
  check_owned "$artifacts_unit"
  if [ ! -e "$unit" ] && [ ! -e "$artifacts_unit" ]; then printf 'Native service definition is absent\n'; exit 0; fi
  if [ -e "$artifacts_unit" ]; then remove_service "$artifacts_unit"; fi
  if [ -e "$unit" ]; then remove_service "$unit"; fi
  printf 'Native service removed; state and credentials were retained.\n'
  exit 0
fi
token_file= agents_file= artifacts= port=43131
while [ "$#" -gt 0 ]; do
  case "$1" in
    --token-file) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; token_file=$2; shift 2 ;;
    --agents-file) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; agents_file=$2; shift 2 ;;
    --port) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; port=$2; shift 2 ;;
    --artifacts) artifacts=1; shift ;;
    *) usage >&2; exit 2 ;;
  esac
done
case "$port" in ''|*[!0-9]*) printf 'Invalid port\n' >&2; exit 1 ;; esac
[ "${#port}" -le 5 ] && [ "$((10#$port))" -ge 1 ] && [ "$((10#$port))" -le 65535 ] || { printf 'Invalid port\n' >&2; exit 1; }
port=$((10#$port))
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
binary="$script_dir/agent-relay"
artifactd="$script_dir/artifactd"
# artifactd's defaults, which are also the Python artifact service's.
artifact_port=43126 content_port=43127
state="$HOME/.local/state/agent-relay-native-service"
if [ "$platform" = linux ] && [[ "$binary" = *'$'* ]]; then
  printf 'Package binary path cannot contain $ on Linux\n' >&2
  exit 1
fi
for path in "$HOME" "$token_file" "$agents_file" "$binary" "$state"; do
  [[ "$path" = /* ]] && [[ "$path" != *$'\n'* ]] && [[ "$path" != *$'\r'* ]] || { printf 'Paths must be absolute and single-line\n' >&2; exit 1; }
done
[ -f "$binary" ] && [ ! -L "$binary" ] && [ -x "$binary" ] || { printf 'Package binary unavailable\n' >&2; exit 1; }
[ -z "$artifacts" ] || { [ -f "$artifactd" ] && [ ! -L "$artifactd" ] && [ -x "$artifactd" ]; } || { printf 'Package artifactd unavailable\n' >&2; exit 1; }
[ -f "$agents_file" ] && [ ! -L "$agents_file" ] || { printf 'Registry file unavailable\n' >&2; exit 1; }
[ -f "$token_file" ] && [ ! -L "$token_file" ] || { printf 'Private token file required\n' >&2; exit 1; }
if [ "$platform" = linux ]; then
  owner=$(stat -c '%u' "$token_file"); mode=$(stat -c '%a' "$token_file"); size=$(stat -c '%s' "$token_file")
else
  owner=$(stat -f '%u' "$token_file"); mode=$(stat -f '%Lp' "$token_file"); size=$(stat -f '%z' "$token_file")
fi
[ "$owner" = "$uid" ] && [ "$((8#$mode & 8#077))" -eq 0 ] && [ "$size" -gt 0 ] && [ "$size" -le 8192 ] || { printf 'Token file must be private and user-owned\n' >&2; exit 1; }
check_free() {
  local id load
  id=$(service_id "$1")
  [ ! -e "$1" ] && [ ! -L "$1" ] || { printf 'Service definition already exists; refusing overwrite\n' >&2; exit 1; }
  if [ "$platform" = linux ]; then
    # Refuse even a manager-loaded unit with no matching file in our directory.
    load=$(systemctl --user show "$id" --property=LoadState --value)
    [ "$load" = not-found ] || { printf 'Native service identity already loaded\n' >&2; exit 1; }
  else
    launchctl print "gui/$uid" >/dev/null
    if launchctl print "gui/$uid/$id" >/dev/null 2>&1; then printf 'Native service identity already loaded\n' >&2; exit 1; fi
  fi
}
command -v curl >/dev/null 2>&1 || { printf 'curl is required to check the services\n' >&2; exit 1; }
answers() { curl --noproxy '*' --silent --fail --output /dev/null --max-time 1 "http://127.0.0.1:$1/healthz"; }
check_free "$unit"
# Otherwise the health check below could be answered by another process.
! answers "$port" || { printf 'Something already answers on port %s; stop it or choose --port.\n' "$port" >&2; exit 1; }
if [ -n "$artifacts" ]; then
  check_free "$artifacts_unit"
  [ "$port" != "$artifact_port" ] && [ "$port" != "$content_port" ] || { printf 'Port %s belongs to the artifact service\n' "$port" >&2; exit 1; }
  for used in "$artifact_port" "$content_port"; do
    status=0
    curl --noproxy '*' --silent --output /dev/null --max-time 2 "http://127.0.0.1:$used/" || status=$?
    # 7 is "connection refused": anything else means something is there.
    [ "$status" -eq 7 ] || { printf 'Port %s is in use. Stop the Python artifact service first (com.agent-relay.artifacts on macOS, agent-relay-artifacts.service on Linux).\n' "$used" >&2; exit 1; }
  done
fi
umask 077
mkdir -p "$(dirname "$unit")"
# Restrict substitutions to one-line paths and escape each manager's syntax.
systemd_quote() { printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/%/%%/g'; }
xml_quote() { printf '%s' "$1" | sed -e 's/\&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g' -e "s/'/\&apos;/g"; }
tmp=$(mktemp "$(dirname "$unit")/.agent-relay-native.XXXXXXXX")
artifacts_tmp=
trap 'rm -f "$tmp" ${artifacts_tmp:+"$artifacts_tmp"}' EXIT
if [ "$platform" = linux ]; then
  cat > "$tmp" <<EOF
# $marker
[Unit]
Description=Agent Relay native service
[Service]
ExecStart="$(systemd_quote "$binary")" serve
Environment="AGENT_RELAY_HOST=127.0.0.1"
Environment="AGENT_RELAY_PORT=$port"
Environment="AGENT_RELAY_STATE_DIR=$(systemd_quote "$state")"
Environment="XDG_STATE_HOME=$(systemd_quote "$state/xdg")"
Environment="AGENT_RELAY_AGENTS_FILE=$(systemd_quote "$agents_file")"
Environment="AGENT_RELAY_TOKEN_FILE=$(systemd_quote "$token_file")"
UnsetEnvironment=AGENT_RELAY_TOKEN A2A_RELAY_TOKEN A2A_RELAY_TOKEN_FILE AGENT_RELAY_WORKER_TOKEN AGENT_RELAY_TEAM_TOKEN AGENT_RELAY_PARENT_TASK_ID
Restart=on-failure
[Install]
WantedBy=default.target
EOF
else
  # A comment is kept on its own line for ownership checks.
  cat > "$tmp" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!--
# $marker
-->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>com.agent-relay.native</string>
<key>ProgramArguments</key><array><string>$(xml_quote "$binary")</string><string>serve</string></array>
<key>EnvironmentVariables</key><dict>
<key>AGENT_RELAY_HOST</key><string>127.0.0.1</string>
<key>AGENT_RELAY_PORT</key><string>$port</string>
<key>AGENT_RELAY_STATE_DIR</key><string>$(xml_quote "$state")</string>
<key>XDG_STATE_HOME</key><string>$(xml_quote "$state/xdg")</string>
<key>AGENT_RELAY_AGENTS_FILE</key><string>$(xml_quote "$agents_file")</string>
<key>AGENT_RELAY_TOKEN_FILE</key><string>$(xml_quote "$token_file")</string>
<key>AGENT_RELAY_TOKEN</key><string></string><key>A2A_RELAY_TOKEN</key><string></string>
<key>A2A_RELAY_TOKEN_FILE</key><string></string>
</dict><key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict></plist>
EOF
fi
if [ -n "$artifacts" ]; then
  artifacts_tmp=$(mktemp "$(dirname "$artifacts_unit")/.agent-relay-native.XXXXXXXX")
  # No state folder is set: artifactd's default is the Python service's.
  if [ "$platform" = linux ]; then
    cat > "$artifacts_tmp" <<EOF
# $marker
[Unit]
Description=Agent Relay native artifact service
[Service]
ExecStart="$(systemd_quote "$artifactd")" serve
Environment="AGENT_ARTIFACTS_HOST=127.0.0.1"
Environment="AGENT_ARTIFACTS_PORT=$artifact_port"
Environment="AGENT_ARTIFACTS_CONTENT_PORT=$content_port"
UnsetEnvironment=AGENT_ARTIFACTS_ALLOW_REMOTE
Restart=on-failure
[Install]
WantedBy=default.target
EOF
  else
    cat > "$artifacts_tmp" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!--
# $marker
-->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>com.agent-relay.native.artifacts</string>
<key>ProgramArguments</key><array><string>$(xml_quote "$artifactd")</string><string>serve</string></array>
<key>EnvironmentVariables</key><dict>
<key>AGENT_ARTIFACTS_HOST</key><string>127.0.0.1</string>
<key>AGENT_ARTIFACTS_PORT</key><string>$artifact_port</string>
<key>AGENT_ARTIFACTS_CONTENT_PORT</key><string>$content_port</string>
<key>AGENT_ARTIFACTS_ALLOW_REMOTE</key><string></string>
</dict><key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict></plist>
EOF
  fi
fi
# Publishes a definition and starts it, removing it again if the manager fails.
activate() {
  local definition=$2 id
  id=$(service_id "$definition")
  ln "$1" "$definition" || { printf 'Service definition appeared; refusing overwrite\n' >&2; return 1; }
  if [ "$platform" = linux ]; then
    if ! systemctl --user daemon-reload; then
      rm -- "$definition"
      printf 'Service manager reload failed; installation was not started.\n' >&2
      return 1
    fi
    if ! systemctl --user enable --now "$id"; then
      if systemctl --user disable --now "$id"; then
        rm -- "$definition"
        systemctl --user daemon-reload || true
      else
        printf 'Cleanup failed; definition retained for a later uninstall.\n' >&2
      fi
      printf 'Service manager did not confirm installation.\n' >&2
      return 1
    fi
  else
    if ! launchctl bootstrap "gui/$uid" "$definition"; then
      if ! launchctl print "gui/$uid" >/dev/null 2>&1; then
        printf 'Manager state unavailable; definition retained for a later uninstall.\n' >&2
      elif ! launchctl print "gui/$uid/$id" >/dev/null 2>&1 || launchctl bootout "gui/$uid/$id"; then
        rm -- "$definition"
      else
        printf 'Cleanup failed; definition retained for a later uninstall.\n' >&2
      fi
      printf 'Service manager did not confirm installation.\n' >&2
      return 1
    fi
  fi
}
activate "$tmp" "$unit" || exit 1
if [ -n "$artifacts" ] && ! activate "$artifacts_tmp" "$artifacts_unit"; then
  remove_service "$unit" || printf 'Cleanup failed; run uninstall.\n' >&2
  exit 1
fi
printf 'Service manager accepted the request; keep the package binary at %s\n' "$binary"
# Waits about ten seconds for a new service. Nothing is removed when it is silent.
check_health() {
  local attempt
  for ((attempt = 0; attempt < 20; attempt++)); do
    if answers "$2"; then printf '%s answers /healthz on port %s.\n' "$1" "$2"; return 0; fi
    sleep 0.5
  done
  printf '%s does not answer /healthz on port %s; it stays installed. Check the user service status.\n' "$1" "$2" >&2
  return 1
}
status=0
check_health 'Relay service' "$port" || status=3
[ -z "$artifacts" ] || check_health 'Artifact service' "$artifact_port" || status=3
printf 'Authenticated startup was not verified; /healthz needs no token.\n'
exit "$status"
