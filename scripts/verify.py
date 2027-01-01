"""Run quick checks, a subsystem, a source path, the native smoke loop, or the complete Python suite."""
import argparse
import ast
from fnmatch import fnmatchcase
import os
from pathlib import Path
import re
import shlex
import subprocess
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
LINK_RE = re.compile(r"\[[^\]]*\]\(([^)]+)\)")
TICK_RE = re.compile(r"`([^`]+)`")
PATH_TOKEN_RE = re.compile(
    r"(?:(?:src|docs|scripts|test|rust|skills|\.agents)/[\w./+*-]+|[\w.-]+\.(?:py|md|cjs|js|sh|toml|json|tla|css|html))"
)
SYMBOL_RE = re.compile(r"\b([A-Za-z_][\w]*)\.([A-Za-z_][\w]*)\b")
SKIP_LINK_PREFIXES = ("http://", "https://", "mailto:")
NATIVE_BUILD = "cargo build --locked --manifest-path rust/relay/Cargo.toml"
NATIVE_SMOKE = (
    ("rust/relay/tests/parity.py", "live_and_offline"),
    ("rust/relay/tests/service.py", "auth_and_public_status"),
    ("rust/relay/tests/service.py", "echo_and_idempotency"),
    ("rust/relay/tests/service.py", "named_sessions"),
    ("rust/relay/tests/compat_698.py", "team_compat_698"),
)


def doc_files(root):
    files = [root / "AGENTS.md", root / "docs" / "development.md"]
    skills = root / ".agents" / "skills"
    if skills.is_dir():
        files.extend(sorted(skills.glob("*/SKILL.md")))
    return [path for path in files if path.is_file()]


def path_exists(root, doc, ref):
    ref = ref.split("#", 1)[0].strip().rstrip(".,);:")
    if not ref or ref.startswith(SKIP_LINK_PREFIXES) or ref.startswith(("~", "/")):
        return True
    if "/target/" in ref or ref.endswith("/target") or ref.endswith("target/debug/agent-relay"):
        return True
    cleaned = ref.rstrip("/")
    if "*" in cleaned:
        return any(root.glob(cleaned))
    candidates = [root / cleaned, doc.parent / cleaned]
    name = Path(cleaned).name
    if "/" not in cleaned:
        candidates.extend([root / "src" / name, root / "test" / name, root / "scripts" / name,
                           doc.parent / name])
        if cleaned.startswith("test_") and not cleaned.endswith(".py"):
            candidates.append(root / "test" / f"{cleaned}.py")
    return any(candidate.exists() for candidate in candidates)


def symbol_exists(root, module, name):
    files = {
        "TeamStore": root / "src" / "teams.py",
        "artifact_store": root / "src" / "artifact_store.py",
        "teams": root / "src" / "teams.py",
    }
    path = files.get(module)
    if path is None or not path.is_file():
        return False
    text = path.read_text(encoding="utf-8")
    return re.search(rf"^\s*def {re.escape(name)}\(", text, re.M) is not None


def state_table_tests(text):
    rows = [line.strip().strip("|").split("|") for line in text.splitlines() if line.startswith("|")]
    return {name: row[0].strip() for row in rows for name in TICK_RE.findall(row[-1])}


def defined_native_tests(root):
    relay = root / "rust" / "relay"
    sources = [*relay.glob("src/*.rs"), *relay.glob("tests/*.rs"), *relay.glob("tests/*.py")]
    return {name for path in sources for name in re.findall(r"\b(?:def|fn) (\w+)\(", path.read_text(encoding="utf-8"))}


def check_docs(root):
    errors = []
    for doc in doc_files(root):
        relative = doc.relative_to(root).as_posix()
        text = doc.read_text(encoding="utf-8")
        state_tests = state_table_tests(text) if doc.parent.name == "verify-work" else {}
        if state_tests:
            defined = defined_native_tests(root)
            errors.extend(f"{relative}: the row for '{state}' names {name}, which does not exist. Name the test that proves the row"
                          for name, state in state_tests.items() if name not in defined)
        for target in LINK_RE.findall(text):
            href = target.split("#", 1)[0].strip()
            if not href or href.startswith(SKIP_LINK_PREFIXES):
                continue
            resolved = (doc.parent / href).resolve()
            try:
                resolved.relative_to(root.resolve())
            except ValueError:
                errors.append(f"{relative}: link escapes the repository: {href}")
                continue
            if not resolved.exists():
                errors.append(f"{relative}: missing link target {href}")
        for raw in TICK_RE.findall(text):
            for token in PATH_TOKEN_RE.findall(raw):
                if "/" not in token and not token.endswith((".py", ".md", ".cjs", ".sh")):
                    continue
                if not path_exists(root, doc, token):
                    errors.append(f"{relative}: missing path {token}")
            if raw.startswith("test_") and "/" not in raw and " " not in raw and raw not in state_tests:
                if not path_exists(root, doc, raw):
                    errors.append(f"{relative}: missing path {raw}")
        if doc.name == "SKILL.md" and doc.parent.name == "verify-message-delivery":
            for module, name in SYMBOL_RE.findall(text):
                if name in {"py", "md", "js", "sh", "json", "tla"}:
                    continue
                if module in {"TeamStore", "artifact_store", "teams"} and not symbol_exists(root, module, name):
                    errors.append(f"{relative}: missing symbol {module}.{name}")
            for line in text.splitlines():
                if "`src/teams.py`" in line or "`src/artifact_store.py`" in line:
                    source = root / ("src/teams.py" if "src/teams.py" in line else "src/artifact_store.py")
                    body = source.read_text(encoding="utf-8") if source.is_file() else ""
                    for symbol in TICK_RE.findall(line):
                        if "." in symbol or "/" in symbol or not symbol or symbol[0].isdigit():
                            continue
                        if re.fullmatch(r"[A-Za-z_][\w]*", symbol) and f"def {symbol}(" not in body:
                            errors.append(f"{relative}: missing symbol {symbol} in {source.relative_to(root).as_posix()}")
        if doc.name == "SKILL.md" and doc.parent.name == "verify-doorway-claims":
            source = root / "src" / "funnel_doorway.py"
            body = source.read_text(encoding="utf-8") if source.is_file() else ""
            for symbol in ("issue", "authenticate", "dispatch_tool", "inspect_job",
                           "approval_view", "approve", "deny", "revoke"):
                if f"`{symbol}`" in text and f"def {symbol}(" not in body:
                    errors.append(f"{relative}: missing symbol {symbol} in src/funnel_doorway.py")
    return errors


def check_schema(root):
    script = root / "scripts" / "generate_team_schemas.py"
    if not script.is_file():
        return []
    result = subprocess.run([sys.executable, str(script), "--check"], cwd=root,
                            capture_output=True, text=True)
    if result.returncode:
        detail = (result.stderr or result.stdout).strip() or "native team schemas are stale"
        return [f"scripts/generate_team_schemas.py: {detail}"]
    return []


def native_target_dir():
    target = Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "rust/relay/target")
    return target if target.is_absolute() else ROOT / target


def prepare_native_binary():
    override = os.environ.get("AGENT_RELAY_NATIVE_BIN")
    if override:
        path = Path(override)
        if not path.is_file():
            print(
                f"native relay binary missing: AGENT_RELAY_NATIVE_BIN={override} is not a file. "
                f"Fix the path, or unset it to rebuild the checkout-local binary with {NATIVE_BUILD}",
                file=sys.stderr,
            )
            return None
        print(f"native binary: {path.resolve()} (explicit AGENT_RELAY_NATIVE_BIN; checkout freshness not established)", flush=True)
        return path
    target = native_target_dir()
    binary = target / "debug" / "agent-relay"
    command = [*NATIVE_BUILD.split(), "--bin", "agent-relay"]
    try:
        build = subprocess.run(command, cwd=ROOT, env={**os.environ, "CARGO_TARGET_DIR": str(target)},
                               capture_output=True, text=True)
        detail = (build.stderr or build.stdout).strip()
        failed = build.returncode != 0
    except OSError as exc:
        detail, failed = str(exc), True
    if failed:
        print(
            f"native rebuild failed; refusing to smoke-test the existing binary {binary}\n{detail}\n"
            f"fix the build, then rerun: CARGO_TARGET_DIR={target} {NATIVE_BUILD}",
            file=sys.stderr,
        )
        return None
    if not binary.is_file():
        print(
            f"native rebuild finished but {binary} does not exist; refusing to smoke-test another binary\n"
            f"rerun: CARGO_TARGET_DIR={target} {NATIVE_BUILD}",
            file=sys.stderr,
        )
        return None
    print(f"native binary: {binary} (rebuilt from this checkout; freshness established)", flush=True)
    return binary


def run_native(pattern):
    binary = prepare_native_binary()
    if binary is None:
        return 1
    env = {
        **os.environ,
        "AGENT_RELAY_NATIVE_BIN": str(binary),
        "CARGO_TARGET_DIR": str(binary.parents[1]),
    }
    failed = 0
    matched = 0
    files = []
    for relative, default_filter in NATIVE_SMOKE:
        if relative not in files:
            files.append(relative)
        if pattern:
            continue
        command = [sys.executable, str(ROOT / relative), "-k", default_filter]
        result = subprocess.run(command, cwd=ROOT, env=env, capture_output=True, text=True)
        sys.stdout.write(result.stdout)
        sys.stderr.write(result.stderr)
        if "Ran 0 tests" in result.stderr or "NO TESTS RAN" in result.stderr:
            print(f"no native tests matched {default_filter} in {relative}", file=sys.stderr)
            failed = 1
        elif result.returncode:
            failed = 1
        else:
            matched += 1
    if pattern:
        for relative in files:
            command = [sys.executable, str(ROOT / relative), "-k", pattern]
            result = subprocess.run(command, cwd=ROOT, env=env, capture_output=True, text=True)
            sys.stdout.write(result.stdout)
            sys.stderr.write(result.stderr)
            if result.returncode == 0 and "Ran 0 tests" not in result.stderr and "NO TESTS RAN" not in result.stderr:
                matched += 1
            elif result.returncode not in (0, 5):
                failed = 1
        if not matched:
            print(f"no native tests matched {pattern!r}", file=sys.stderr)
            return 1
    return failed


def modules(target):
    if target.startswith("src/") and target.endswith(".py") and (ROOT / target).is_file():
        for group, (sources, _) in GROUPS.items():
            if any(fnmatchcase(Path(target).stem, name) for name in sources.split()):
                target = group
                break
    if target.startswith("test/test_") and target.endswith(".py") and (ROOT / target).is_file():
        return {Path(target).stem}
    if target not in GROUPS:
        raise ValueError(f"unknown target {target!r}. Choose a group, native, or a Python source/test path")
    names = set()
    for pattern in GROUPS[target][1].split():
        module, _, cls = pattern.partition(".")
        matches = list((ROOT / "test").glob(f"test_{module}.py"))
        if not matches:
            raise ValueError(f"no files for {pattern}")
        names.update(path.stem + ("." + cls if cls else "") for path in matches)
    return names


def changed_checks(raw):
    """Return recommended commands for one repository-relative changed path."""
    path = Path(raw)
    if path.is_absolute():
        try:
            raw = path.resolve().relative_to(ROOT).as_posix()
        except ValueError:
            return []
    path = os.path.normpath(raw).replace(os.sep, "/")
    if path == ".." or path.startswith("../") or not raw:
        return []

    def under(*prefixes):
        return any(path == prefix or path.startswith(prefix + "/") for prefix in prefixes)

    relay = [
        "cargo test --locked --manifest-path rust/relay/Cargo.toml",
        NATIVE_BUILD,
        "python3 scripts/verify.py native",
    ]
    artifact = ["cargo test --locked --manifest-path rust/Cargo.toml"]
    if under("rust/relay"):
        return relay
    if path in ("rust", "rust/build_revision.rs"):
        return relay + artifact
    if path in ("rust/Cargo.toml", "rust/Cargo.lock", "rust/build.rs"):
        return artifact
    if under("rust/src", "rust/tests"):
        return artifact
    if under("skills/agent-relay", "src/console", "src/team_board") or path == "pyproject.toml":
        if path.startswith("src/console/"):
            return relay + ["node test/overlay.test.cjs"]
        return relay
    if (under("src") and path.endswith(".py")) or fnmatchcase(path, "test/test_*.py"):
        try:
            modules(path)
        except ValueError:
            return []
        return [f"python3 scripts/verify.py {shlex.quote(path)}"]
    return []


def print_changed_checks(paths):
    commands = ["python3 scripts/verify.py fast"]
    unknown = []
    for path in paths:
        checks = changed_checks(path)
        if not checks:
            unknown.append(path)
        commands.extend(checks)
    print("Suggested verification commands (none were run):")
    for command in dict.fromkeys(commands):
        print(f"  {command}")
    for path in unknown:
        print(f"Unmapped path: {path}. Choose checks from docs/development.md.", file=sys.stderr)
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("targets", nargs="*", default=None, help=", ".join([*GROUPS, "native"]))
    parser.add_argument("-k", metavar="TEXT", help="filter by test name")
    parser.add_argument("--changed", nargs="+", metavar="PATH",
                        help="print suggested checks for changed paths without running them")
    args = parser.parse_args()
    os.chdir(ROOT)
    if args.changed is not None:
        if args.targets or args.k is not None:
            parser.error("run --changed without targets or -k")
        return print_changed_checks(args.changed)
    if not args.targets:
        args.targets = ["fast"]
    sys.path[:0] = [str(ROOT / "test"), str(ROOT)]
    started = time.monotonic()
    if args.targets == ["native"]:
        code = run_native(args.k)
        print(f"native smoke elapsed {time.monotonic()-started:.2f}s")
        return code
    if "native" in args.targets:
        parser.error("run native alone: python3 scripts/verify.py native [-k TEXT]")
    if "fast" in args.targets:
        for directory in ("src", "scripts", "test"):
            for path in sorted(Path(directory).rglob("*.py")):
                source = path.read_bytes()
                ast.parse(source, filename=str(path), feature_version=(3, 9))
                compile(source, str(path), "exec")
        drift = check_docs(ROOT) + check_schema(ROOT)
        if drift:
            for item in drift:
                print(item, file=sys.stderr)
            print("fast is a subset: documentation or native team schema drift check failed. "
                  "Python tests, Rust Cargo tests and native smoke tests did not run.",
                  file=sys.stderr)
            return 1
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
    if "fast" in args.targets:
        checks = ["Python syntax", "documentation drift"]
        if (ROOT / "scripts" / "generate_team_schemas.py").is_file():
            checks.append("native team schema drift")
        print(f"fast is a subset. Passed: {', '.join(checks)}.")
        filtered = f" filtered by -k {args.k!r}" if args.k else ""
        print(f"Running Python tests{filtered}: {', '.join(sorted(names))}.")
        print("This verification does not run Rust Cargo tests or native smoke tests.", flush=True)
    result = unittest.TextTestRunner().run(suite)
    executed = result.testsRun - len(result.skipped)
    if not executed:
        parser.error("no tests executed (all skipped)")
    print(f"Executed {executed}, skipped {len(result.skipped)}, elapsed {time.monotonic()-started:.2f}s")
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
