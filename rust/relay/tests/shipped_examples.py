import json
import os
import re
import subprocess
import unittest

from helper import PYTHON, ROOT, TOKEN, Relay

SKILL = ROOT / "skills/agent-relay/SKILL.md"
USE_CASES = ROOT / "skills/agent-relay/references/use-cases.md"
ADAPTERS = ROOT / "skills/agent-relay/references/adapters.md"


def _frontmatter_lines():
    with open(SKILL, encoding="utf-8") as handle:
        text = handle.read()
    if not text.startswith("---\n"):
        raise AssertionError("SKILL.md must start with a frontmatter block")
    return text.split("---\n", 2)[1].splitlines()


class SkillFrontmatterTests(unittest.TestCase):
    def test_description_is_a_block_or_quoted_scalar(self):
        lines = _frontmatter_lines()
        index = next(i for i, line in enumerate(lines) if line.startswith("description:"))
        value = lines[index][len("description:"):].strip()
        self.assertTrue(
            value in (">-", ">", "|", "|-") or value.startswith('"') or value.startswith("'"),
            "description must be a block scalar or quoted, so a ': ' cannot break YAML",
        )
        if value in (">-", ">", "|", "|-"):
            for continuation in lines[index + 1:]:
                if not continuation.strip():
                    continue
                self.assertTrue(
                    continuation.startswith((" ", "\t")),
                    "block scalar continuation must be indented: %r" % continuation,
                )

    def test_description_parses_when_yaml_is_available(self):
        try:
            import yaml
        except ImportError:
            self.skipTest("PyYAML not installed")
        with open(SKILL, encoding="utf-8") as handle:
            text = handle.read()
        frontmatter = text.split("---\n", 2)[1]
        data = yaml.safe_load(frontmatter)
        self.assertIsInstance(data.get("description"), str)
        self.assertTrue(data["description"].strip())

    def test_wait_example_stops_only_after_a_terminal_response(self):
        with open(USE_CASES, encoding="utf-8") as handle:
            text = handle.read()
        # Check the actual loop instead of unrelated words elsewhere in the guide.
        self.assertRegex(text, r"wait_task\(taskId=task.id, maxWaitMs=110000\)\s+"
                               r"if not task\.waitExpired:\s+break")
        self.assertNotIn("waitMs=600000", text)


class CodexSandboxDocsTests(unittest.TestCase):
    def test_docs_say_workspace_write_blocks_every_socket_and_show_the_network_option(self):
        for path in (ADAPTERS, USE_CASES):
            with open(path, encoding="utf-8") as handle:
                text = handle.read()
            for needle in ("blocks every socket", "127.0.0.1",
                           "-c sandbox_workspace_write.network_access=true", "opens all network"):
                self.assertIn(needle, text, "%s is missing %r" % (path, needle))


class ExamplesWork(unittest.TestCase):
    def relay(self, agents, **options):
        relay = Relay(agents, **options)
        self.addCleanup(relay.close)
        return relay

    def test_every_registry_in_the_documents_loads(self):
        documents = [ROOT / "README.md", SKILL, *sorted((ROOT / "skills").glob("*/references/*.md"))]
        registries = [(path.name, json.loads(block)) for path in documents
                      for block in re.findall(r"```json\n(\{.*?)```", path.read_text(), re.S)
                      if '"agents"' in block and '"revision"' not in block]
        self.assertGreaterEqual(len(registries), 5)
        relay = self.relay([], env={"PATH": "/usr/bin:/bin"})
        for name, registry in registries:
            with self.subTest(document=name, agents=[agent["id"] for agent in registry["agents"]]):
                relay.write_registry(registry)
                status, answer = relay.reload()
                self.assertEqual(status, 200, answer)
                listed = relay.request("GET", "/v1/agents")[1]["agents"]
                self.assertEqual([agent["id"] for agent in listed], [agent["id"] for agent in registry["agents"]])

    def test_the_network_option_of_the_shipped_registry_reaches_the_worker_only_when_it_is_chosen(self):
        registry = json.loads((ROOT / "config/agents.example.json").read_text())
        codex = next(agent for agent in registry["agents"] if agent["id"] == "codex")
        show = ["-c", "import json, sys; print(json.dumps(sys.argv[1:]))"]
        relay = self.relay({"id": "shown", "command": PYTHON, "args": [*show, *codex["args"]], "options": codex["options"]})
        network = ["-c", "sandbox_workspace_write.network_access=true"]
        for options, added in (({}, []), ({"network": "on"}, network)):
            task = relay.run_task(agentId="shown", input="hello", options=options)
            self.assertEqual(json.loads(task["output"]), [*codex["args"], *added, "hello"])
        self.assertEqual(relay.submit(agentId="shown", input="hello", options={"network": "off"})[1]["error"],
                         "invalid_option_value")

    def test_the_adapter_to_copy_answers_a_task(self):
        relay = self.relay({"id": "copied", "type": "stdio", "command": PYTHON,
                            "args": [str(ROOT / "examples/stdio_adapter.py")]})
        task = relay.run_task(agentId="copied", input="hello")
        self.assertEqual((task["status"], task["output"]), ("completed", "example harness received: hello"))

    def test_the_smoke_script_asks_an_agent_and_refuses_a_token_that_could_change_the_request(self):
        relay = self.relay({"id": "pong", "command": "/bin/echo", "args": ["PONG"]})

        def smoke(token):
            return subprocess.run(["bash", str(ROOT / "scripts/smoke.sh"), "pong", "5000"], capture_output=True, text=True,
                                  timeout=30, env={**os.environ, "AGENT_RELAY_URL": relay.base, "AGENT_RELAY_TOKEN": token})
        done = smoke(TOKEN)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("status:   completed", done.stdout)
        for token in ('x"y', 'abc\nurl = "http://127.0.0.1:1"'):
            refused = smoke(token)
            self.assertEqual(refused.returncode, 1)
            self.assertIn("may only contain letters, digits", refused.stderr)
        self.assertEqual(len(relay.request("GET", "/v1/tasks")[1]["tasks"]), 1)


if __name__ == "__main__":
    unittest.main()
