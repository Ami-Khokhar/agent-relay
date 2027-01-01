"""Run full unittest discovery in parallel, preserving module and class fixtures."""
import argparse
import os
import tempfile
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "test"))
import run_env


def run(path, ports):
    start = time.monotonic()
    result = subprocess.run(
        [sys.executable, "-m", "unittest", "discover", "-s", "test", "-p", path.name],
        cwd=ROOT, env={**os.environ, "RELAY_TEST_PORTS": ports},
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    return result, time.monotonic() - start


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jobs", type=int, default=4, choices=range(1, 9))
    args = parser.parse_args()
    paths = list((ROOT / "test").glob("test_*.py"))
    if not paths:
        parser.error("no test modules found")
    run_env.prepare()
    # Separate discovery per filename is equivalent only for a flat test directory.
    # Fall back to standard discovery if packages or glob metacharacters appear.
    if (any((ROOT / "test").glob("*/__init__.py"))
            or any(not p.stem.isidentifier() for p in paths)):
        return subprocess.call([sys.executable, "-m", "unittest", "discover",
                                "-s", "test", "-p", "test_*.py"], cwd=ROOT)
    failures = []
    start = time.monotonic()
    with tempfile.TemporaryDirectory() as ports, ThreadPoolExecutor(max_workers=args.jobs) as pool:
        futures = {pool.submit(run, p, ports): p for p in sorted(paths, key=lambda p: -p.stat().st_size)}
        for future in as_completed(futures):
            result, seconds = future.result()
            name = futures[future].name
            if result.returncode:
                failures.append(name)
            print(f"{name} ({seconds:.2f}s)", flush=True)
            sys.stdout.buffer.write(result.stdout)
            sys.stdout.flush()
    print(f"{len(paths)} modules in {time.monotonic()-start:.2f}s. Failures: {failures}")
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
