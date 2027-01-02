import argparse
import ast
import importlib.util
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
PYTHON_FOLDERS = ("scripts", "examples", "src", "rust/relay/tests")
PAGE_TESTS = ("rust/tests", "rust/relay/tests")
CHECKS = {
    "fast": "documents, Python code and the scripts of the pages, in seconds",
    "artifactd": "the artifact service",
    "relay": "the relay: unit tests, a build and every test against that build",
}
LINK_RE = re.compile(r"\[[^\]]*\]\(([^)]+)\)")
TICK_RE = re.compile(r"`([^`]+)`")
BLOCK_RE = re.compile(r"^ *```.*?^ *```", re.M | re.S)
PATH_TOKEN_RE = re.compile(
    r"(?:(?:src|docs|scripts|rust|skills|\.agents)/[\w./+*-]+|[\w.-]+\.(?:py|rs|md|cjs|js|sh|toml|json|tla|css|html))"
)
FUNCTIONS_RE = re.compile(r"^\s*[-|] `([\w/]+\.rs)`\s*[:|](.*)$", re.M)
ANSWER_RE = re.compile(r"`[45]\d\d (\w+_\w+)`")
ANSWER_ROW_RE = re.compile(r"^\| [45]\d\d \|([^|]*)\|", re.M)
SETTING_RE = re.compile(r"\b(?:AGENT_RELAY|A2A_RELAY|AGENT_ARTIFACTS)_[A-Z0-9_]*[A-Z0-9]\b")
CODE_LINE_RE = re.compile(r"^- Code: (.*)$", re.MULTILINE)
SOURCE_FILE_RE = re.compile(r"[\w./-]+\.(?:py|rs|sh|js)\b")
TEST_COMMAND_RE = re.compile(r"(cargo test|scripts/ci_tests\.py)((?: +[^\s`|#;&]+)+)")
OPTIONS_WITH_A_VALUE = ("--manifest-path", "--bin", "--test", "--jobs", "--binary", "-k")
SKIP_LINK_PREFIXES = ("http://", "https://", "mailto:")
OFFERS = "docs/what-relay-offers.txt"
REPOSITORY = "https://github.com/Ami-Khokhar/agent-relay"
GONE_RE = re.compile(rf"^gone (.+) {re.escape(REPOSITORY)}/(?:issues|pull|discussions)/\d+#(?:issuecomment-|discussion_r|discussioncomment-|pullrequestreview-)\d+$")
ADDRESS_RE = re.compile(r"\b(GET|POST|PUT|PATCH|DELETE) (/v1(?:/(?:[\w-]+|:\w+|\{\w+\}|<\w+>))+)")


def guides(root):
    files = [root / "AGENTS.md", root / "rust/AGENTS.md", root / "rust/relay/tests/AGENTS.md", root / "docs/development.md"]
    return [path for path in files if path.is_file()] + sorted((root / ".agents/skills").glob("*/SKILL.md"))


def documents(root):
    found = [path for place in ("*.md", "rust/*.md", "rust/relay/*.md", "rust/relay/tests/*.md", "docs/**/*.md",
                                "skills/**/*.md", ".agents/**/*.md") for path in sorted(root.glob(place))]
    return [path for path in found if not path.is_relative_to(root / "docs/decisions/superseded")]


def path_exists(root, doc, ref):
    ref = ref.split("#", 1)[0].strip().rstrip(".,);:")
    if not ref or ref.startswith((*SKIP_LINK_PREFIXES, "~", "/")) or "/target/" in ref or ref.endswith("/target"):
        return True
    cleaned = ref.rstrip("/")
    if "*" in cleaned:
        return any(root.glob(cleaned))
    folders = [root, doc.parent]
    if "/" not in cleaned:
        folders += [root / "scripts", root / "rust/relay/src", root / "rust/relay/tests"]
    return any((folder / cleaned).exists() for folder in folders)


def code_in(text):
    return BLOCK_RE.findall(text) + TICK_RE.findall(BLOCK_RE.sub("", text))


def rust_code(root):
    return "".join(source.read_text(encoding="utf-8") for folder in ("rust/src", "rust/relay/src")
                   for source in sorted((root / folder).rglob("*.rs")))


def check_docs(root):
    errors = []
    program = rust_code(root)
    for doc in documents(root):
        relative = doc.relative_to(root).as_posix()
        text = doc.read_text(encoding="utf-8")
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
        for code in ANSWER_RE.findall(text) + TICK_RE.findall(" ".join(ANSWER_ROW_RE.findall(text))):
            if f'"{code}"' not in program:
                errors.append(f"{relative}: no program answers {code}")
        errors += [f"{relative}: no program reads {name}" for name in sorted(set(SETTING_RE.findall(text))) if name not in program]
    for doc in sorted((root / "docs/decisions").glob("*.md")):
        text = doc.read_text(encoding="utf-8")
        for path in dict.fromkeys(TICK_RE.findall("".join(CODE_LINE_RE.findall(text))) + SOURCE_FILE_RE.findall(text)):
            if not path_exists(root, root / "AGENTS.md", path):
                errors.append(f"{doc.relative_to(root).as_posix()}: missing path {path}")
    for doc in guides(root):
        relative = doc.relative_to(root).as_posix()
        text = doc.read_text(encoding="utf-8")
        for raw in code_in(text):
            for token in PATH_TOKEN_RE.findall(raw):
                if "/" not in token and not token.endswith((".py", ".rs", ".md", ".cjs", ".sh")):
                    continue
                if not path_exists(root, doc, token):
                    errors.append(f"{relative}: missing path {token}")
        for file, listed in FUNCTIONS_RE.findall(text):
            source = (root / file).read_text(encoding="utf-8") if (root / file).is_file() else ""
            for name in TICK_RE.findall(listed):
                if re.fullmatch(r"[a-z_]\w*", name) and not re.search(rf"\bfn {name}\b", source):
                    errors.append(f"{relative}: no function {name} in {file}")
    return errors


def guide_addresses(root):
    guides = [guide for guide in documents(root) if not guide.is_relative_to(root / "docs/decisions")]
    return {f"address {method} " + re.sub(r":\w+|\{\w+\}|<\w+>|\b[A-Z][A-Z_]+\b", "x", path)
            for guide in guides for method, path in ADDRESS_RE.findall(guide.read_text(encoding="utf-8"))}


def offered(root):
    return (root / OFFERS).read_text(encoding="utf-8").splitlines() if (root / OFFERS).is_file() else []


def list_problem(new, missing):
    told = [f"{what}:\n  " + "\n  ".join(sorted(lines)) for what, lines in (
        (f"{OFFERS} lacks this, so add it", new),
        (f"Relay does not offer this any more. Put it back, or ask the owner before you take it out of {OFFERS}", missing)) if lines]
    return ["\n".join(told)] if told else []


def git(root, *args):
    try:
        done = subprocess.run(["git", *args], cwd=root, capture_output=True, text=True)
    except FileNotFoundError:
        return None
    return None if done.returncode else done.stdout.strip()


def offers_on_main(root):
    head, main = git(root, "rev-parse", "HEAD"), git(root, "merge-base", "origin/main", "HEAD")
    if main in (None, head) and git(root, "rev-parse", "--verify", "HEAD^2"):
        main = git(root, "rev-parse", "HEAD^1")
    return main and git(root, "show", f"{main}:{OFFERS}")


def check_offers(root, before):
    now, before = offered(root), before.splitlines()
    errors = list_problem(guide_addresses(root) - set(now), ())
    agreed = [line for record in now if record not in before for line in GONE_RE.findall(record)]
    taken = [line for line in before if not line.startswith("gone ") and line not in now and line not in agreed]
    if taken:
        errors.append("main offers this and this branch takes it away:\n  " + "\n  ".join(taken)
                      + "\nAsk the owner first, and leave it in until the owner has answered. Do not write the answer yourself."
                      f"\nAfter a yes, add one line for each to {OFFERS}, with the link to the comment of the owner:\n  gone {taken[0]} {REPOSITORY}/issues/NUMBER#issuecomment-NUMBER")
    return errors


def options_and_names(line):
    options, names, words = {}, [], iter(line.split())
    for word in words:
        if word in OPTIONS_WITH_A_VALUE:
            options[word] = next(words, "")
        elif not word.startswith("-"):
            names.append(word)
    return options, names


def tested_modules(source):
    places = (path.relative_to(source).with_suffix("").parts for path in source.rglob("*.rs")
              if "#[test]" in path.read_text(encoding="utf-8"))
    return ["::".join(place[:-1] if place[-1] == "mod" else place) + "::" for place in places]


def missing_python_tests(tests, names, text):
    files = tuple(f"{Path(name).stem}." for name in names)
    missing = [f"no test file is named {file[:-1]}" for file in files if not any(test.startswith(file) for test in tests)]
    if not any(text in test and test.startswith(files or "") for test in tests):
        missing.append(f"no test in {' '.join(names) or 'any file'} has {text} in its name")
    return missing


def check_commands(root):
    modules = {f"{crate}/Cargo.toml": tested_modules(root / crate / "src") for crate in ("rust", "rust/relay")}
    tests = [f"{path.stem}.{test}" for path in (root / "rust/relay/tests").glob("*.py")
             for test in re.findall(r"^    def (test_\w+)", path.read_text(encoding="utf-8"), re.M)]
    errors = []
    for doc in sorted((root / ".github/workflows").glob("*.yml")) + documents(root):
        text = doc.read_text(encoding="utf-8")
        code = text if doc.suffix == ".yml" else "\n".join(code_in(text))
        for program, line in TEST_COMMAND_RE.findall(code.replace("\\\n", " ")):
            if "<" in line:
                continue
            options, names = options_and_names(line)
            if program == "cargo test":
                tested = modules.get(options.get("--manifest-path"), [])
                missing = [f"no module with a test is named {name}" for name in names if not any(name in module for module in tested)]
            else:
                missing = missing_python_tests(tests, names, options.get("-k", ""))
            errors += [f"{doc.relative_to(root).as_posix()}: {reason}" for reason in missing]
    return errors


def check_python_syntax(root):
    errors = []
    for folder in PYTHON_FOLDERS:
        for path in sorted((root / folder).rglob("*.py")):
            try:
                ast.parse(path.read_bytes(), filename=str(path), feature_version=(3, 9))
            except SyntaxError as error:
                errors.append(f"{path.relative_to(root)}:{error.lineno}: {error.msg} (the minimum is Python 3.9)")
    return errors


def commands(check):
    if check == "fast":
        pages = [str(path.relative_to(ROOT)) for folder in PAGE_TESTS for path in sorted((ROOT / folder).glob("*.test.cjs"))]
        return [[sys.executable, "-m", "ruff", "check"], ["node", "--test", *pages]]
    if check == "artifactd":
        return [["cargo", "test", "--locked", "--manifest-path", "rust/Cargo.toml"]]
    return [["cargo", "test", "--locked", "--manifest-path", "rust/relay/Cargo.toml"],
            [sys.executable, "scripts/ci_tests.py"]]


def missing_tool(command):
    if command[1:3] == ["-m", "ruff"]:
        return None if importlib.util.find_spec("ruff") else "ruff"
    return None if shutil.which(command[0]) else command[0]


def succeeds(command):
    own = {name: value for name, value in os.environ.items() if not name.startswith(("AGENT_RELAY_", "A2A_"))}
    with tempfile.TemporaryDirectory(prefix="", dir=os.path.realpath(tempfile.gettempdir())) as folder:
        code = subprocess.run(command, cwd=ROOT, env={**own, "TMPDIR": folder}).returncode
        left = sorted(os.listdir(folder))
    if left and not code:
        print(f"a test left these behind in its temporary folder: {', '.join(left)}")
    return not code and not left


def run(check):
    skipped = []
    if check == "fast":
        before = offers_on_main(ROOT)
        errors = check_python_syntax(ROOT) + check_docs(ROOT) + check_commands(ROOT) + check_offers(ROOT, before or "")
        if errors:
            print("\n".join(errors), file=sys.stderr)
            return [f"{len(errors)} problems in Python syntax, in what documents and workflows name or in what Relay offers"], []
        if before is None:
            skipped.append(f"what this branch takes away: found no {OFFERS} on main")
    for command in commands(check):
        shown = shlex.join("python3" if part == sys.executable else part for part in command)
        tool = missing_tool(command)
        if tool and check == "fast":
            skipped.append(f"{shown}: {tool} is not installed")
            continue
        print(f"$ {shown}", flush=True)
        if tool or not succeeds(command):
            return [shown + (f": {tool} is not installed" if tool else "")], skipped
    return [], skipped


def checks_for(path):
    def under(*places):
        return any(path == place or path.startswith(place + "/") for place in places)
    workflow = path == ".github/workflows/agent-checks.yml"
    checks = []
    if workflow or under("rust") and not under("rust/relay"):
        checks.append("artifactd")
    if workflow or under("rust", "skills", ".agents/skills", "config", "scripts", "src", "examples", "README.md", OFFERS):
        checks.append("relay")
    return checks


def main():
    parser = argparse.ArgumentParser(
        description="Run every check of this repository, or only the ones you name.", formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="\n".join(f"  {name:10} {text}" for name, text in CHECKS.items()))
    parser.add_argument("checks", nargs="*", metavar="CHECK", help="one or more of: " + ", ".join(CHECKS))
    parser.add_argument("--changed", nargs="+", metavar="PATH", help="only name the checks that these paths need")
    args = parser.parse_args()
    if args.changed:
        if args.checks:
            parser.error("name checks or changed paths, not both")
        needed = {"fast"}.union(*map(checks_for, args.changed))
        print(" ".join(name for name in CHECKS if name in needed))
        return 0
    unknown = [name for name in args.checks if name not in CHECKS]
    if unknown:
        parser.error(f"unknown check {unknown[0]}. Choose from {', '.join(CHECKS)}. "
                     "For one test of the relay: python3 scripts/ci_tests.py FILE -k TEXT")
    chosen = [name for name in CHECKS if not args.checks or name in args.checks]
    failed, skipped, lines = [], [], []
    for check in chosen:
        started = time.monotonic()
        problems, unchecked = run(check)
        failed += problems
        skipped += unchecked
        lines.append(f"{'FAILED' if problems else 'passed'} {check} in {time.monotonic() - started:.1f} s")
    print("\n" + "\n".join(lines))
    for line in skipped:
        print(f"not checked: {line}")
    for line in failed:
        print(f"FAILED {line}")
    left = [name for name in CHECKS if name not in chosen]
    if left:
        print(f"Did not run: {', '.join(left)}. python3 scripts/verify.py runs everything.")
    return int(bool(failed))


if __name__ == "__main__":
    sys.exit(main())
