# Working on Agent Relay

You need Rust and Python 3.9 or newer, and Node 20 or newer for the pages. The
relay itself needs only Rust: Python runs the tests. Use synthetic fixtures and
leave installed services alone.

Use [verify-work](../.agents/skills/verify-work/SKILL.md) to judge whether a
change is good, and not only correct, before you build it and before delivery.
The [table of parts](../AGENTS.md#where-things-are) names the code and the tests of each
part. The [guide for tests](../rust/relay/tests/AGENTS.md) says where a test goes.

## One command runs every check

```sh
python3 scripts/verify.py                    # everything, before you ship
python3 scripts/verify.py fast               # seconds: documents, Python code, pages
python3 scripts/verify.py --changed PATH...  # names the checks that these paths need
```

CI runs the same command and picks the checks for the changed paths in the same
way. `fast` also finds a document that names a missing link, an error code that no
program answers, a setting that no program reads or a test that does not exist, a
document for agents that names a missing file or function, and a decision that names a
missing source file. A workflow that asks for a Rust test that does not exist fails
too, because `cargo test` calls that a success. It runs Ruff 0.12.12 when that is installed, and says so when it is not.
Ruff finds undefined names, unused imports and accidental redefinitions. Nothing
formats the code.

For inbox, claim, lease or acknowledgement changes, also run the
[message delivery model](../.agents/skills/verify-message-delivery/SKILL.md).

## The closest test first

There are two Rust crates. Neither has a library target, so unit tests live in the
binary target and integration tests in `tests/`:

| Crate | Unit tests | Tests of the built program |
|---|---|---|
| The relay, `rust/relay/` | `cargo test --locked --manifest-path rust/relay/Cargo.toml --bin agent-relay <substring>` | `python3 scripts/ci_tests.py <file> -k <substring>`, and `cargo test --locked --manifest-path rust/relay/Cargo.toml --test <target>` |
| The artifact service, `rust/` | `cargo test --locked --manifest-path rust/Cargo.toml --bin artifactd <substring>` | `python3 scripts/ci_tests.py artifact_cli`, and `cargo test --locked --manifest-path rust/Cargo.toml --test cli` |

`--bin` and `--test` also limit what Cargo compiles, which a bare name does not.
Use `-- --list` after the same target to see names. `ci_tests.py` builds the relay
before it tests, so it never tests an old program. It spreads the tests over four
processes. Use `--jobs 2` on a small computer, and `--binary PATH` to test another
program. Commit before you run the tests of updates, drains and the installer: a
program built from changes that are not committed names no commit, and they fail.

On a Mac the usual temporary folder is behind a link, which the relay refuses for its
data. `verify.py` follows the link. For a Cargo command of your own, first run
`export TMPDIR="$(cd "${TMPDIR:-/tmp}" && pwd -P)"`.

The sandbox tests need a Mac with `sandbox-exec`, and Linux skips them.
`real_install.py` installs real services. It runs only in the CI job `install`.

## CLI, API and service changes: try the program

Unit tests alone do not prove what a person or an agent sees. For a change of the
CLI, the API or the service, use the program itself. One command builds this
checkout, starts its relay with an `echo` agent in a throwaway home, runs your
command against it and removes everything again:

```sh
python3 scripts/try_relay.py agent-relay status
python3 scripts/try_relay.py sh -c 'agent-relay tasks submit --agent echo --input hello --wait-ms 5000 && agent-relay status'
python3 scripts/try_relay.py        # a shell, for as long as you like
```

`agent-relay` is the program of this checkout there, and `$AGENT_RELAY_PORT` and
`$AGENT_RELAY_TOKEN` reach its HTTP interface.

A development build cannot reach your own relay: it refuses your real home, its
default ports are ten higher than those of an installed relay, and it talks to no
real launchd or systemd. So a test that forgets a setting fails and harms nothing.
A build from changes that are not committed reports forty `d` as its commit. A
release build reports none, and cannot be installed.

Report the exact command, what you saw, the number of tests that passed and failed,
and every skip or gap, so that a reviewer can judge the evidence. Before you ship,
also run `git diff --check`.

[Decisions](decisions.md), [doorway](cloud-doorway.md), [updates](release-updates.md)
and [artifacts](artifacts.md) describe the contracts of these parts.
