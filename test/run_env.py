import atexit
import os
from pathlib import Path
import shutil
import signal
import site
import subprocess
import sys
import time

CHECKOUT = Path(__file__).resolve().parents[1]
PRIVATE = ("AGENT_RELAY_", "A2A_", "AGENT_ARTIFACTS_", "XDG_")
CHOSEN_BINARY = "AGENT_RELAY_NATIVE_BIN"
UNANSWERED = {
    "A2A_RELAY_AUTOSTART": "0",
    "A2A_RELAY_URL": "http://127.0.0.1:1",
    "AGENT_ARTIFACTS_URL": "http://127.0.0.1:1",
}


def refuse_the_owners_files(event, args):
    if (event == "open" and "HOME" not in os.environ
            and str(args[0]).startswith(os.path.expanduser("~/.config/agent-relay"))):
        raise RuntimeError(f"A test without HOME opened {args[0]}. Keep HOME when a test clears the environment.")


sys.addaudithook(refuse_the_owners_files)


def is_running(folder):
    try:
        os.kill(int(folder.name), 0)
    except PermissionError:
        pass
    except (ProcessLookupError, ValueError):
        return False
    return folder.is_dir()


def commands(*options):
    listing = subprocess.run(["/bin/ps", "axww", *options, "-o", "pid=,command="], capture_output=True, text=True,
                             errors="replace", env={}).stdout
    return {int(pid): command for pid, _, command in (line.strip().partition(" ") for line in listing.splitlines())}


def started_by(run):
    mark = f" RELAY_TEST_RUN={run} "
    plain = commands()
    marked = {pid: text for pid, text in commands("-E" if sys.platform == "darwin" else "e").items()
              if pid != os.getpid() and pid in plain and mark in text[len(plain[pid]):] + " "}
    return {pid: plain[pid] for pid in marked}


def signal_all(pids, number):
    for pid in pids:
        try:
            os.kill(pid, number)
        except ProcessLookupError:
            pass


def stop_processes(run):
    try:
        left = started_by(run)
    except OSError as error:
        print(f"Tests could not look for processes that they left running: {error}", file=sys.stderr)
        return {}
    signal_all(left, signal.SIGTERM)
    deadline = time.monotonic() + 2
    while (remaining := started_by(run)) and time.monotonic() < deadline:
        time.sleep(.1)
    signal_all(remaining, signal.SIGKILL)
    for pid, command in left.items():
        print(f"stopped a process that the tests left running: {pid} {command}", file=sys.stderr)
    return left


def stop_processes_when_the_run_ends(run):
    sys.stdin.buffer.read()
    sys.exit(bool(stop_processes(run)))


def start_helper(run):
    return subprocess.Popen([sys.executable, "-IS", __file__, str(run)], stdin=subprocess.PIPE, env={}, start_new_session=True)


def finish(helper, owner):
    if os.getpid() != owner:
        return
    sys.stdout.flush()
    sys.stderr.flush()
    helper.communicate()
    if helper.returncode:
        os._exit(1)


def create_run(runs):
    runs.mkdir(parents=True, exist_ok=True)
    run = runs / str(os.getpid())
    for folder in runs.iterdir():
        if folder == run or not is_running(folder):
            stop_processes(folder)
            shutil.rmtree(folder, ignore_errors=True)
    for folder in (run, run / "home", run / "tmp"):
        folder.mkdir(mode=0o700)
    return run


def create_writable_run():
    refusals = []
    for runs in (Path.home() / ".cache/agent-relay-tests", CHECKOUT / ".test-run"):
        try:
            run = create_run(runs.resolve())
        except OSError as error:
            refusals.append(f"{runs}: {error}")
            continue
        if refusals:
            print(f"Tests run in {run}, because of {refusals[0]}", file=sys.stderr)
        return run
    sys.exit("Tests need a writable folder. Make one of these writable:\n" + "\n".join(refusals))


def prepare():
    marker = os.environ.get("RELAY_TEST_RUN")
    if marker and is_running(Path(marker)):
        return
    run = create_writable_run()
    os.environ.setdefault("CARGO_HOME", str(Path.home() / ".cargo"))
    os.environ.setdefault("RUSTUP_HOME", str(Path.home() / ".rustup"))
    os.environ.setdefault("PYTHONUSERBASE", site.getuserbase())
    for name in list(os.environ):
        if name.startswith(PRIVATE) and name != CHOSEN_BINARY:
            del os.environ[name]
    os.environ.update({
        **UNANSWERED,
        "HOME": str(run / "home"),
        "TMPDIR": str(run / "tmp"),
        "GIT_CEILING_DIRECTORIES": str(run),
        "RELAY_TEST_RUN": str(run),
    })
    atexit.register(finish, start_helper(run), os.getpid())


if __name__ == "__main__":
    stop_processes_when_the_run_ends(Path(sys.argv[1]))
