"""Pin the pre-cutover launch inventory (issue #705, part of #698).

These tests record what this tree does today, in a temporary HOME and from
source. They do not switch any default. If a launch path moves, the matching
test should fail and docs/cutover-inventory.md should be updated in the same PR.
"""
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIVE_FIELDS = (
    "**Current command:**",
    "**Rust replacement:**",
    "**State location:**",
    "**Missing behavior:**",
    "**Smoke command:**",
)


def run(args, env, cwd=ROOT, timeout=30):
    return subprocess.run(
        [str(a) for a in args],
        cwd=str(cwd),
        env=env,
        stdin=subprocess.DEVNULL,
        text=True,
        capture_output=True,
        timeout=timeout,
    )


def base_env(home):
    env = dict(os.environ)
    env["HOME"] = str(home)
    for key in (
        "AGENT_RELAY_URL", "A2A_RELAY_URL", "AGENT_RELAY_PORT", "A2A_RELAY_PORT",
        "AGENT_RELAY_AGENTS_FILE", "A2A_AGENTS_FILE", "AGENT_RELAY_TOKEN_FILE",
        "AGENT_RELAY_AUTOSTART", "A2A_RELAY_AUTOSTART",
    ):
        env.pop(key, None)
    return env


def read(path):
    return (ROOT / path).read_text(encoding="utf-8")


def doc_text():
    """The inventory with wrapped lines joined, so a phrase may span two lines."""
    return " ".join(read("docs/cutover-inventory.md").split())


def rust_sources():
    return "\n".join(path.read_text(encoding="utf-8")
                     for path in sorted((ROOT / "rust/relay/src").iterdir())
                     if path.suffix in (".rs", ".json"))


def rust_commands():
    """The top-level subcommand names that clap derives from `enum Command`."""
    body = re.search(r"^enum Command \{\n(.*?)^\}", read("rust/relay/src/main.rs"),
                     re.M | re.S).group(1)
    names = re.findall(r"^    ([A-Z]\w*)", body, re.M)
    return {re.sub(r"(?<!^)(?=[A-Z])", "-", name).lower() for name in names}


class CutoverInventoryDoc(unittest.TestCase):
    def test_doc_covers_nine_launch_paths_with_five_fields_each(self):
        text = read("docs/cutover-inventory.md")
        names = (
            "install-service.sh", "install-native-service.sh", "update.sh",
            "CLI", "MCP", "Onboarding", "Timers", "Artifacts", "Doorway",
        )
        sections = dict(re.findall(r"^## (\d)\. (.*?)(?=^## |\Z)", text, re.M | re.S))
        self.assertEqual(sorted(sections), [str(n) for n in range(1, 10)])
        for number, name in enumerate(names, 1):
            section = sections[str(number)]
            self.assertIn(name, section.splitlines()[0])
            for field in FIVE_FIELDS:
                self.assertIn(field, section, f"section {number} lacks {field}")


class RustReplacementPin(unittest.TestCase):
    """Facts read from source. Rust is not built here."""

    def test_rust_has_every_python_subcommand_and_the_listed_extras(self):
        done = run([sys.executable, ROOT / "src/cli.py", "help"],
                   dict(os.environ, PYTHONDONTWRITEBYTECODE="1"))
        listed = done.stdout.split("commands: ", 1)[1]
        python = {item.split()[0] for item in listed.split(", ")}
        extras = {"serve", "mcp", "inspect", "release", "console", "doorway"}
        self.assertEqual(rust_commands(), python | extras)
        for name in python | extras:
            self.assertIn(f"`{name}`", doc_text())

    def test_mcp_tools_missing_from_rust_are_the_ones_listed(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(base_env(tmp), A2A_RELAY_AUTOSTART="0",
                       PYTHONDONTWRITEBYTECODE="1")
            request = {"jsonrpc": "2.0", "id": 1, "method": "tools/list"}
            done = subprocess.run(
                [sys.executable, str(ROOT / "src/mcp_server.py")], env=env,
                input=json.dumps(request) + "\n", text=True,
                capture_output=True, timeout=30)
        names = [tool["name"] for tool in
                 json.loads(done.stdout.splitlines()[0])["result"]["tools"]]
        rust = rust_sources()
        missing = {name for name in names if f'"{name}"' not in rust}
        self.assertEqual(missing, {
            "list_artifacts", "get_artifact", "publish_artifact",
            "artifact_inbox", "reply_to_comment", "resolve_comment"})
        for name in missing:
            self.assertIn(f"`{name}`", doc_text())
        self.assertIn(f"exposes {len(names)} tools", doc_text())

    def test_listed_rust_gaps_are_still_absent(self):
        # Each entry: what the document says is missing, and whether source now has it.
        rust = rust_sources()
        artifactd = read("rust/src/http.rs")
        package = read("scripts/package-native.sh")
        gaps = {
            "no autostart": "autostart" in rust.lower(),
            "the Funnel Doorway has no Rust version": "funnel" in rust.lower(),
            "`PRODUCTION_PUBLIC_KEYS` is empty": not re.search(
                r"PRODUCTION_PUBLIC_KEYS:[^=]*= &\[\];", rust),
            "does not check the `Host` header": "invalid_host" in artifactd,
            "`artifactd` is not packaged or installed": any(
                "artifactd" in text for text in (
                    package, read("scripts/install-service.sh"),
                    read("scripts/install-native-service.sh"))),
        }
        for phrase, present in gaps.items():
            with self.subTest(gap=phrase):
                self.assertFalse(present, f"update the inventory: {phrase}")
                self.assertIn(phrase, doc_text())

    def test_default_ports_that_collide_are_the_ones_listed(self):
        self.assertIn("port=43125\n", read("scripts/install-native-service.sh"))
        self.assertIn('serve.add_argument("--port", default=43125',
                      read("src/funnel_doorway.py"))
        self.assertIn("default port 43125 is also the default port", doc_text())

    def test_nothing_else_uses_the_consoles_default_port(self):
        consoles = {"rust/relay/src/console_server.rs", "src/owner_console.py"}
        port = re.search(r"default_value_t = (\d+)",
                         read("rust/relay/src/console_server.rs")).group(1)
        users = {str(path.relative_to(ROOT))
                 for folder in ("src", "rust/src", "rust/relay/src", "scripts", "skills")
                 for path in (ROOT / folder).rglob("*")
                 if path.is_file() and port.encode() in path.read_bytes()}
        self.assertEqual(users, consoles)


class InstallServicePin(unittest.TestCase):
    def test_doctor_is_read_only_and_unknown_argument_only_warns(self):
        # Gap pinned: a mistyped flag warns and the run continues, unlike
        # cli.py (exit 2) and update.sh (exit 2).
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp) / "home"
            home.mkdir()
            env = base_env(home)
            env["AGENT_RELAY_DIR"] = str(home / "missing-checkout")
            result = run(["bash", ROOT / "scripts/install-service.sh",
                          "--bogus-typo", "--doctor"], env)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("warning: unknown argument: --bogus-typo", result.stderr)
            self.assertIn("artifact service: not present", result.stdout)
            self.assertEqual(list(home.rglob("*")), [],
                             "--doctor must not create anything in HOME")

    def test_install_refuses_foreign_or_symlinked_agent_relay_command(self):
        for kind in ("foreign", "symlink"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as tmp:
                home = Path(tmp) / "home"
                checkout = Path(tmp) / "checkout"
                (checkout / "src").mkdir(parents=True)
                (checkout / "src/server.py").write_text("# fixture\n", encoding="utf-8")
                command = home / ".local/bin/agent-relay"
                command.parent.mkdir(parents=True)
                original = "#!/bin/sh\necho foreign not from the installer\n"
                if kind == "symlink":
                    command.symlink_to("/bin/true")
                else:
                    command.write_text(original, encoding="utf-8")
                env = base_env(home)
                env["AGENT_RELAY_DIR"] = str(checkout)
                result = run(["bash", ROOT / "scripts/install-service.sh"], env)
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("refusing to replace", result.stderr)
                if kind == "symlink":
                    self.assertTrue(command.is_symlink())
                else:
                    self.assertEqual(command.read_text(encoding="utf-8"), original)
                self.assertFalse((home / "Library/LaunchAgents").exists())
                self.assertFalse((home / ".config/systemd").exists())

    def test_python_installer_defaults_are_unchanged(self):
        text = (ROOT / "scripts/install-service.sh").read_text(encoding="utf-8")
        self.assertIn("WITH_UPDATE_TIMER=1", text)
        self.assertIn("21600", text)
        self.assertIn("43124", text)
        self.assertIn("43126", text)
        self.assertNotIn("com.agent-relay.native", text)
        self.assertNotIn("install-native-service", text)


class UpdateScriptPin(unittest.TestCase):
    def test_unknown_argument_exits_2_before_touching_anything(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp) / "home"
            home.mkdir()
            env = base_env(home)
            env["AGENT_RELAY_DIR"] = str(home / "checkout")
            result = run(["bash", ROOT / "scripts/update.sh", "--bogus"], env)
            self.assertEqual(result.returncode, 2)
            self.assertIn("usage:", result.stderr)
            self.assertEqual(list(home.rglob("*")), [])

    def test_failed_pull_records_failed_status_in_temp_checkout(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp) / "home"
            checkout = Path(tmp) / "checkout"
            home.mkdir()
            checkout.mkdir()
            env = base_env(home)
            env["AGENT_RELAY_DIR"] = str(checkout)
            env["GIT_CONFIG_NOSYSTEM"] = "1"

            def git(*args):
                done = subprocess.run(
                    ["git", "-C", str(checkout), *args], env=env,
                    stdin=subprocess.DEVNULL, text=True,
                    capture_output=True, timeout=30)
                self.assertEqual(done.returncode, 0, done.stderr)

            git("init", "-q")
            git("config", "user.email", "fixture@example.invalid")
            git("config", "user.name", "Fixture")
            (checkout / "a.txt").write_text("fixture\n", encoding="utf-8")
            git("add", "a.txt")
            git("commit", "-qm", "fixture")
            result = run(["bash", ROOT / "scripts/update.sh"], env)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            status = checkout / ".git/agent-relay-update-status.json"
            self.assertTrue(status.is_file(), "failed pull must record its outcome")
            self.assertIn('"outcome":"failed"', status.read_text(encoding="utf-8"))


class CliPin(unittest.TestCase):
    def test_info_names_temp_home_token_and_unknown_command_exits_2(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp) / "home"
            home.mkdir()
            env = base_env(home)
            env["AGENT_RELAY_PORT"] = "43199"
            info = run([sys.executable, ROOT / "src/cli.py", "info"], env)
            self.assertEqual(info.returncode, 0, info.stderr)
            self.assertIn("relay: http://127.0.0.1:43199", info.stdout)
            self.assertIn(f"token: {home}/.config/agent-relay/token", info.stdout)
            self.assertIn(f"checkout: {ROOT}", info.stdout)
            unknown = run([sys.executable, ROOT / "src/cli.py", "boguscmd"], env)
            self.assertEqual(unknown.returncode, 2)
            self.assertIn("unknown command: boguscmd", unknown.stderr)
            pin = run([sys.executable, ROOT / "src/cli.py", "doorway-pin"], env)
            self.assertEqual(pin.returncode, 2)
            self.assertIn("doorway-pin <agent-id> <absolute-cwd>", pin.stderr)


class McpAutostartPin(unittest.TestCase):
    SNIPPET = (
        "import sys; sys.path.insert(0, sys.argv[1]); import mcp_server;"
        "print(mcp_server._autostart_enabled());"
        "print(mcp_server._maybe_start_relay(sys.argv[2]))"
    )

    def _probe(self, env, url):
        env = dict(env, PYTHONDONTWRITEBYTECODE="1")
        done = subprocess.run(
            [sys.executable, "-c", self.SNIPPET, str(ROOT / "src"), url],
            env=env, stdin=subprocess.DEVNULL, text=True,
            capture_output=True, timeout=30)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout.splitlines()

    def test_autostart_off_and_nonloopback_never_spawn_a_relay(self):
        # Gap pinned: Python MCP autostarts server.py detached for loopback
        # URLs; the Rust `mcp` command has no autostart at all.
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp) / "home"
            home.mkdir()
            off = base_env(home)
            off["A2A_RELAY_AUTOSTART"] = "0"
            self.assertEqual(self._probe(off, "http://127.0.0.1:43124"),
                             ["False", "False"])
            on = base_env(home)
            self.assertEqual(self._probe(on, "http://192.0.2.10:43124"),
                             ["True", "False"])
            self.assertEqual(list(home.rglob("*")), [],
                             "a refused autostart must spawn and write nothing")


class OnboardingPin(unittest.TestCase):
    def test_setup_warns_and_continues_but_installs_no_service(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp) / "home"
            config = home / ".config/agent-relay/agents.json"
            config.parent.mkdir(parents=True)
            config.write_text("{}", encoding="utf-8")
            env = base_env(home)
            env["AGENT_RELAY_SOURCE"] = str(ROOT)
            env["AGENT_RELAY_SKIP_SELF_TEST"] = "1"
            result = run(["bash", ROOT / "skills/agent-relay/scripts/setup.sh",
                          "--bogus-typo"], env)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("warning: unknown argument: --bogus-typo", result.stderr)
            self.assertIn("Register the MCP server", result.stdout)
            self.assertIn("src/mcp_server.py", result.stdout)
            self.assertFalse((home / "Library/LaunchAgents").exists())
            self.assertFalse((home / ".config/systemd").exists())


class NativeNotDefaultPin(unittest.TestCase):
    def test_default_installer_installs_python_runtime_not_native(self):
        # Finding 6 (#717): exercise the default launch path, not file
        # absence. The no-flag install runs in a temp HOME with fake
        # launchctl/systemctl shims first on PATH, so no real service
        # manager is touched. The optional native installer/binary may
        # exist in the checkout; the default must still select Python.
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp) / "home"
            home.mkdir()
            fakebin = Path(tmp) / "fakebin"
            fakebin.mkdir()
            manager_log = Path(tmp) / "manager.log"
            manager_log.write_text("", encoding="utf-8")
            shim = '#!/bin/sh\nprintf "%s\\n" "$0 $*" >> "$FAKE_MANAGER_LOG"\n'
            for name in ("launchctl", "systemctl"):
                tool = fakebin / name
                tool.write_text(shim, encoding="utf-8")
                tool.chmod(0o755)
            env = base_env(home)
            env["AGENT_RELAY_DIR"] = str(ROOT)
            env["FAKE_MANAGER_LOG"] = str(manager_log)
            env["PATH"] = f"{fakebin}{os.pathsep}{env.get('PATH', '')}"
            result = run(["bash", ROOT / "scripts/install-service.sh"], env)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            definitions = {}
            for folder in (home / "Library/LaunchAgents",
                           home / ".config/systemd/user"):
                if folder.is_dir():
                    for path in folder.iterdir():
                        if path.is_file():
                            definitions[path.name] = path.read_text(encoding="utf-8")
            self.assertTrue(definitions,
                            "default install wrote no service/unit in temp HOME")
            joined = "\n".join(definitions.values())
            self.assertIn(str(ROOT / "src/server.py"), joined)
            self.assertIn("release_discovery.py", joined)
            self.assertNotIn("agent-relay-native", joined)
            self.assertNotIn("install-native-service", joined)
            wrapper = home / ".local/bin/agent-relay"
            self.assertTrue(wrapper.is_file(),
                            "default install wrote no agent-relay command")
            # The installer %q-escapes the checkout path in the wrapper.
            wrapper_text = wrapper.read_text(encoding="utf-8").replace("\\ ", " ")
            self.assertIn(str(ROOT / "src/cli.py"), wrapper_text)
            self.assertNotIn("native", wrapper_text)
            info = run([wrapper, "info"], env)
            self.assertEqual(info.returncode, 0, info.stdout + info.stderr)
            self.assertIn("relay: http://127.0.0.1:43124", info.stdout)
            self.assertIn(f"token: {home}/.config/agent-relay/token", info.stdout)
            self.assertIn(f"checkout: {ROOT}", info.stdout)
            manager = manager_log.read_text(encoding="utf-8")
            self.assertIn("agent-relay", manager)
            self.assertNotIn("native", manager)


if __name__ == "__main__":
    unittest.main()
