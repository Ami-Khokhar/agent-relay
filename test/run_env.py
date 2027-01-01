import os
from pathlib import Path
import shutil
import site
import sys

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


def create_run(runs):
    runs.mkdir(parents=True, exist_ok=True)
    run = runs / str(os.getpid())
    for folder in runs.iterdir():
        if folder == run or not is_running(folder):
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
