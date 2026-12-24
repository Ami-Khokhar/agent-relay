"""Run quick checks, a subsystem, a source path or the complete Python suite."""
import argparse
import ast
from fnmatch import fnmatchcase
import os
from pathlib import Path
import sys
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
# Each group maps source stems to the test modules that own the behavior.
GROUPS = {
    "doorway": ("doorway_* cloud_doorway owner_console funnel_* native_worker", "*doorway* owner_console screened_intake native_worker funnel_mcp_probe"),
    "core": ("server named_sessions cli pressure relay_status", "relay adapters cli_bin delegation options pressure queued_reload "
             "security readonly roles task_render retention lifecycle http_wait discovery named_sessions preference_admission "
             "worker_lineage relay_status"),
    "mcp": ("mcp_server mcp_skills feedback", "mcp mcp_skills team_mcp e2e feedback skill preferences_mcp"),
    "preferences": ("delegation_preferences preferences_cli",
                    "delegation_preferences preference_admission preferences_cli preferences_mcp preference_compat_719h"),
    "teams": ("team*", "team*"),
    "delivery": ("delivery inbox_cli", "delivery_api inbox_clients artifact_delivery team_delivery"),
    "workflows": ("workflows", "workflows"),
    "history": ("execution_history conversation_history history_cli", "execution_history conversation_history history_api history_clients"),
    "updates": ("release_* safe_update update_*", "release_* safe_update* update*"),
    "artifacts": ("artifact_*", "artifact*"),
    "fast": ("", "doorway_jev doorway_pin doorway_claims native_worker verify preference_compat_719h"),
    "mac": ("", "native_worker.MacDoorwayTests"),
    "all": ("", "*"),
}


def modules(target):
    if target.startswith("src/") and target.endswith(".py") and (ROOT / target).is_file():
        for group, (sources, _) in GROUPS.items():
            if any(fnmatchcase(Path(target).stem, name) for name in sources.split()):
                target = group
                break
    if target.startswith("test/test_") and target.endswith(".py") and (ROOT / target).is_file():
        return {Path(target).stem}
    if target not in GROUPS:
        raise ValueError(f"unknown target {target!r}. Choose a group or a Python source/test path")
    names = set()
    for pattern in GROUPS[target][1].split():
        module, _, cls = pattern.partition(".")
        matches = list((ROOT / "test").glob(f"test_{module}.py"))
        if not matches:
            raise ValueError(f"no files for {pattern}")
        names.update(path.stem + ("." + cls if cls else "") for path in matches)
    return names


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("targets", nargs="*", default=["fast"], help=", ".join(GROUPS))
    parser.add_argument("-k", metavar="TEXT", help="filter by test name")
    args = parser.parse_args()
    os.chdir(ROOT)
    sys.path[:0] = [str(ROOT / "test"), str(ROOT)]
    started = time.monotonic()
    if "fast" in args.targets:
        for directory in ("src", "scripts", "test"):
            for path in sorted(Path(directory).rglob("*.py")):
                source = path.read_bytes()
                ast.parse(source, filename=str(path), feature_version=(3, 9))
                compile(source, str(path), "exec")
    try:
        selected = set().union(*(modules(target) for target in args.targets))
    except ValueError as exc:
        parser.error(str(exc))
    loader = unittest.TestLoader()
    if args.k:
        loader.testNamePatterns = [f"*{args.k}*"]
    # A whole module already includes any explicitly selected class in it.
    names = [name for name in selected if "." not in name or name.split(".")[0] not in selected]
    suite = loader.loadTestsFromNames(sorted(names))
    if not suite.countTestCases():
        parser.error("no tests matched")
    result = unittest.TextTestRunner().run(suite)
    executed = result.testsRun - len(result.skipped)
    if not executed:
        parser.error("no tests executed (all skipped)")
    print(f"Executed {executed}, skipped {len(result.skipped)}, elapsed {time.monotonic()-started:.2f}s")
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
