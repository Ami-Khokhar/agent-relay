import argparse
from concurrent.futures import ProcessPoolExecutor, as_completed
from concurrent.futures.process import BrokenProcessPool
import faulthandler
import importlib
import io
from multiprocessing import get_context, resource_tracker
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
TESTS = ROOT / "rust/relay/tests"
SECONDS_FOR_A_TEST = 480
BUILD = ["cargo", "build", "--quiet", "--locked", "--manifest-path"]
CRATES = [ROOT / folder / "Cargo.toml" for folder in ("rust/relay", "rust")]
sys.path.insert(0, str(TESTS))


def flat(suite):
    for item in suite:
        yield from flat(item) if isinstance(item, unittest.TestSuite) else (item,)


def find(files):
    homes, groups, skipped = {}, {}, {}
    for file in files:
        try:
            module = importlib.import_module(file)
        except unittest.SkipTest as reason:
            skipped[file] = str(reason)
            continue
        for test in flat(unittest.defaultTestLoader.loadTestsFromModule(module)):
            homes[test.id()] = {type(test).__module__, getattr(test, test._testMethodName).__module__}
            groups[test.id()] = type(test) if getattr(test, "one_at_a_time", False) else test.id()
    return homes, groups, skipped


def run(names, running):
    results = []
    for name in names:
        Path(running, str(os.getpid())).write_text(name)
        faulthandler.dump_traceback_later(SECONDS_FOR_A_TEST, exit=True)
        started, output = time.monotonic(), io.StringIO()
        suite = unittest.defaultTestLoader.loadTestsFromName(name)
        result = unittest.TextTestRunner(output, verbosity=0, buffer=True).run(suite)
        faulthandler.cancel_dump_traceback_later()
        reasons = [reason for _, reason in result.skipped]
        results.append((name, result.wasSuccessful(), reasons, output.getvalue(), time.monotonic() - started))
    return results


def main():
    parser = argparse.ArgumentParser(description="Build the relay and run the tests in rust/relay/tests against it.")
    parser.add_argument("files", nargs="*", help="test files by name, for example sandbox (default: all)")
    parser.add_argument("--binary", type=Path, help="test this relay and build none")
    parser.add_argument("--jobs", type=int, default=4, choices=range(1, 17), metavar="N")
    parser.add_argument("-k", action="append", default=[], metavar="TEXT", help="run only the tests whose name has TEXT")
    args = parser.parse_args()
    if args.binary:
        os.environ["AGENT_RELAY_NATIVE_BIN"] = str(args.binary.absolute())
    if "AGENT_RELAY_NATIVE_BIN" not in os.environ:
        for crate in CRATES:
            if subprocess.run([*BUILD, str(crate)]).returncode:
                parser.error("the relay was not built, so no test ran")
    resource_tracker.ensure_running()
    from helper import BINARY
    if not BINARY.is_file():
        parser.error(f"no relay at {BINARY}")
    sources = {path.stem: path.read_text() for path in TESTS.glob("*.py")}
    length_of_a_test = {file: len(text) / text.count("def test_") for file, text in sources.items() if "def test_" in text}
    files = sorted({Path(name).stem for name in args.files} or length_of_a_test)
    if set(files) - set(length_of_a_test):
        parser.error(f"no such test file: {', '.join(sorted(set(files) - set(length_of_a_test)))}")
    homes, groups, skipped = find(files)
    if args.files:
        homes = {name: places for name, places in homes.items() if places & set(files)}
    absent = [file for file in files if file not in skipped and not any(file in places for places in homes.values())]
    absent += [text for text in args.k if not any(text in name for name in homes)]
    if absent:
        parser.error(f"no test ran for: {', '.join(absent)}")
    names = [name for name in homes if not args.k or any(text in name for text in args.k)]
    batches = {}
    for name in sorted(names, key=lambda name: -length_of_a_test[name.split(".")[0]]):
        batches.setdefault(groups[name], []).append(name)

    started, failed, times = time.monotonic(), [], {}
    with tempfile.TemporaryDirectory() as running, ProcessPoolExecutor(args.jobs, get_context("spawn")) as pool:
        for batch in as_completed([pool.submit(run, batch, running) for batch in batches.values()]):
            if isinstance(batch.exception(), BrokenProcessPool):
                continue
            for name, passed, reasons, output, times[name] in batch.result():
                if reasons:
                    skipped[name] = reasons[0]
                if not passed:
                    failed.append(name)
                    print(f"{name}\n{output}", flush=True)
        if len(times) < len(names):
            print(f"a test process ended early, so {len(names) - len(times)} tests have no result")
            failed += sorted({note.read_text() for note in Path(running).iterdir()} - set(times))
    for name, reason in sorted(skipped.items()):
        print(f"skipped {name}: {reason}")
    for name in sorted(times, key=times.get, reverse=True)[:10]:
        print(f"{times[name]:6.1f} s  {name}")
    ran = len(set(times) - set(skipped))
    print(f"{ran} tests in {time.monotonic() - started:.1f} s with {args.jobs} processes, "
          f"{len(skipped)} skipped, {len(failed)} failed")
    for name in failed:
        print(f"FAILED {name}")
    return int(bool(failed) or not ran)


if __name__ == "__main__":
    sys.exit(main())
