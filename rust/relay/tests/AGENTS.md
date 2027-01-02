# Tests of the relay

Everything that needs a running relay, and the tests of the scripts and documents in
this repository, are here. Unit tests are in the Rust module that they test. Tests of
`artifactd` are in `rust/tests/`, and its commands are tested here in `artifact_cli.py`.

Run from the repository root:

```sh
python3 scripts/ci_tests.py sandbox -k token   # one file, one name
python3 scripts/ci_tests.py                    # every Python file here
```

The command builds the relay first. It fails when a file here ran no test. A relay that
is built from changes that are not committed names no commit, and then the tests of
updates, drains and the installer fail. Commit before you run them.

- Use `Relay`, `Teams`, `Doorway` and `Artifactd` from `helper.py`. They start the built
  program in a private home folder and never find the installed relay. Register the
  cleanup at once.
- Never register an agent with the bare name of a real program, such as `claude` or
  `codex`. The test relay would start the program of the person at this computer.
- Start with a valid request. Change one condition, and assert the refusal and that
  nothing else happened.
- Wait for a signal with a limit, not for a fixed time. Keep real time only where the
  time is the behavior under test.
- Report skipped cases. A test on Linux says nothing about the sandbox of a Mac.
- `fixtures/recorded-answers.json` holds whole answers of the relay. When you change one on
  purpose, change it there too. `assert_recorded_answer` in `helper.py` compares them.
- `fixtures/python-state` holds files that the earlier Python service wrote. They prove
  that old data opens. Do not regenerate them.
- `python3 scripts/ci_tests.py native_update -k schema_rollback` tests an update to another
  data schema. It builds the second relay itself. To test the update from an earlier build
  with the same schema, name that build in `RELAY_PREVIOUS_NATIVE_BINARY` and run the file.
